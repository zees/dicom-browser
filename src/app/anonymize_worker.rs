//! Background worker for the "Anonymize…" tab (plan-33 §9.4).
//!
//! Takes the retrieved copies the scope fetch left in the tab's temp folder,
//! runs each through one [`Deidentifier`], and writes the result to the chosen
//! destination. One engine and one [`UidMapper`] serve the whole job, which is
//! what makes references survive: an RTSTRUCT and the images it points at map
//! their UIDs to the same new values.
//!
//! Retrieval already happened, so this is CPU + disk work only. It runs on one
//! thread: the objects are parsed and rewritten in memory and the cost is
//! dominated by IO on the same folder, so a pool would contend rather than
//! help — and a single thread keeps the *replace the originals* path, which
//! deletes files as it goes, sequential and easy to reason about.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;

use dicom_object::DefaultDicomObject;

use crate::backend::DicomBackend;
use crate::backend::zip_writer::{ZipEntry, ZipResult, run_zip};
use crate::config::StoreLayout;
use crate::dicomhelper::deident::{
    DatePolicy, DeidReport, Deidentifier, RetainUids, RunReport, UidMapper, UidMode, UidSource,
};
use crate::dicomhelper::store_layout::{PathParts, relative_dirs, sanitize, sanitize_or};
use crate::ui::anonymize_tab::{AnonMsg, AnonymizeItem, AnonymizeRequest, Destination};

use super::types::TaskResult;

/// Layout used for a folder or zip destination — the same one the ZIP export
/// produces, so an anonymized folder looks like every other export.
const OUTPUT_LAYOUT: StoreLayout = StoreLayout::PatientStudySeries;

pub fn run_anonymize_worker(
    backend: Arc<dyn DicomBackend>,
    browser_id: u64,
    request: AnonymizeRequest,
    tab_tx: Sender<AnonMsg>,
    task_tx: Sender<TaskResult>,
    ctx: egui::Context,
) {
    let started = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    // Held for the whole run: the retrieved copies live in the tab's temp
    // folder, and closing the tab must not delete them out from under us.
    let _temp_guard = Arc::clone(&request.temp_guard);
    let notify = || ctx.request_repaint();
    let fail = |msg: String| {
        let _ = tab_tx.send(AnonMsg::Error(msg));
        notify();
    };

    // ── Build the engine ──────────────────────────────────────────────────
    let uids: Arc<dyn UidSource> = match &request.config.uids {
        UidMode::Retain => Arc::new(RetainUids),
        UidMode::Remap { seed: Some(seed) } => Arc::new(UidMapper::new(seed.clone())),
        UidMode::Remap { seed: None } => Arc::new(UidMapper::random_seed()),
    };
    // `ShiftToAnchor` needs the scope's earliest study date and `ShiftRandom`
    // the patient id; neither is knowable from one object, so the policy is
    // resolved once here and every instance shares it.
    let seed = match &request.config.uids {
        UidMode::Remap { seed: Some(seed) } => seed.clone(),
        _ => request.patient_id.clone(),
    };
    let dates = DatePolicy::resolve(
        request.config.dates,
        request.earliest_study_date.as_deref(),
        &seed,
        &request.patient_id,
    );
    let engine = match Deidentifier::new(request.config.clone(), uids, dates) {
        Ok(engine) => engine,
        Err(errors) => {
            // The tab disables the run button while a rule fails to parse, so
            // this is a belt-and-braces path; report it rather than running a
            // job that quietly ignores a rule the operator wrote.
            fail(format!(
                "custom rules do not parse: {}",
                errors
                    .iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
            return;
        }
    };

    // ── Destination set-up ────────────────────────────────────────────────
    // A zip is built from files staged in a folder next to the temp copies, so
    // the zip writer sees the same shape a folder destination produces.
    let stage_dir;
    let (out_root, zip_dest) = match &request.destination {
        Destination::Folder(root) => (Some(root.clone()), None),
        Destination::Zip(path) => {
            stage_dir = match staging_dir(path) {
                Ok(dir) => dir,
                Err(e) => {
                    fail(e);
                    return;
                }
            };
            (Some(stage_dir.clone()), Some(path.clone()))
        }
        Destination::ReplaceOriginals => (None, None),
    };

    // Replacing needs the archive path of every original, which only the
    // filesystem backend can resolve. Resolve it per series, once.
    let originals = if matches!(request.destination, Destination::ReplaceOriginals) {
        match resolve_originals(&backend, &request.items) {
            Ok(map) => Some(map),
            Err(e) => {
                fail(e);
                return;
            }
        }
    } else {
        None
    };

    // ── The run ───────────────────────────────────────────────────────────
    let total = request.items.len();
    let mut run = RunReport::new(
        started,
        request.profile_label.clone(),
        engine
            .method_codes()
            .into_iter()
            .map(|(value, meaning)| (value.to_owned(), meaning.to_owned()))
            .collect(),
    );
    let mut zip_entries: Vec<ZipEntry> = Vec::new();

    for (idx, item) in request.items.iter().enumerate() {
        match anonymize_one(&engine, item, out_root.as_deref(), originals.as_ref()) {
            Ok(outcome) => {
                run.add(&outcome.report);
                if let (Some(root), Some(rel)) = (out_root.as_ref(), outcome.relative.as_ref()) {
                    zip_entries.push(ZipEntry {
                        archive_path: rel.clone(),
                        source: root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR)),
                    });
                }
                let _ = tab_tx.send(AnonMsg::InstanceDone {
                    changed: outcome.report.len(),
                });
            }
            Err(e) => {
                log::warn!("anonymize {}: {e}", item.sop_uid);
                run.add_failure(item.sop_uid.clone(), e.clone());
                let _ = tab_tx.send(AnonMsg::InstanceError {
                    sop_uid: item.sop_uid.clone(),
                    error: e,
                });
            }
        }
        let _ = tab_tx.send(AnonMsg::Progress {
            done: idx + 1,
            total,
        });
        notify();
    }

    // ── Zip, if that is the destination ───────────────────────────────────
    let destination_label = match (&request.destination, zip_dest) {
        (Destination::ReplaceOriginals, _) => "the source folder".to_owned(),
        (Destination::Folder(root), _) => root.display().to_string(),
        (Destination::Zip(_), Some(dest)) => {
            let (zip_tx, zip_rx) = std::sync::mpsc::channel::<ZipResult>();
            let label = dest.display().to_string();
            run_zip(zip_entries, dest, zip_tx, notify);
            // `run_zip` is synchronous here, so its messages are all waiting.
            let mut zip_error = None;
            while let Ok(msg) = zip_rx.try_recv() {
                if let ZipResult::Error(e) = msg {
                    zip_error = Some(e);
                }
            }
            if let Some(e) = zip_error {
                fail(format!("writing the archive: {e}"));
                return;
            }
            label
        }
        (Destination::Zip(dest), None) => dest.display().to_string(),
    };

    // Replacing rewrote the archive under the browser's feet: the index still
    // holds the original patient name and id until it is re-scanned, so the
    // tree is refreshed before the job reports done (plan-33 §9.3).
    if matches!(request.destination, Destination::ReplaceOriginals) {
        let _ = task_tx.send(TaskResult::AnonymizeDone {
            browser_id,
            written: run.instances_written,
            failed: run.instances_failed,
        });
    }

    run.destination = destination_label;
    let _ = tab_tx.send(AnonMsg::Done {
        report: Box::new(run),
    });
    notify();
}

/// What one instance produced.
struct Outcome {
    report: DeidReport,
    /// Archive-relative path of the written file, for the zip writer. `None`
    /// when the file replaced an original.
    relative: Option<String>,
}

fn anonymize_one(
    engine: &Deidentifier,
    item: &AnonymizeItem,
    out_root: Option<&Path>,
    originals: Option<&std::collections::HashMap<String, PathBuf>>,
) -> Result<Outcome, String> {
    let mut obj = crate::dicomhelper::open::open_lenient(&item.path)
        .map_err(|e| format!("open {}: {e}", item.path.display()))?;
    let report = engine.apply(&mut obj);

    match (out_root, originals) {
        // Replace: write beside the original, then remove it. With new UIDs the
        // file is renamed (a file named after a UID it no longer contains is
        // wrong); with Retain UIDs the name is unchanged and this is an
        // overwrite. Either way the write goes to a temp file first, so a crash
        // cannot leave a truncated file where a valid one was.
        (None, Some(map)) => {
            let original = map
                .get(&item.sop_uid)
                .ok_or_else(|| "no archive path for this instance".to_owned())?;
            let dir = original
                .parent()
                .ok_or_else(|| format!("{} has no parent folder", original.display()))?;
            let final_path = dir.join(format!("{}.dcm", sanitize(&report.new_sop_uid)));
            write_atomic(&obj, &final_path)?;
            if *original != final_path {
                std::fs::remove_file(original)
                    .map_err(|e| format!("removing {}: {e}", original.display()))?;
            }
            Ok(Outcome {
                report,
                relative: None,
            })
        }
        (Some(root), _) => {
            let relative = output_relative_path(item, engine, &report.new_sop_uid);
            let dest = root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("creating {}: {e}", parent.display()))?;
            }
            write_atomic(&obj, &dest)?;
            Ok(Outcome {
                report,
                relative: Some(relative),
            })
        }
        (None, None) => Err("no destination".to_owned()),
    }
}

/// Write to `<dest>.tmp` and rename over `dest`, so an interrupted write never
/// leaves a truncated object behind.
fn write_atomic(obj: &DefaultDicomObject, dest: &Path) -> Result<(), String> {
    let tmp = dest.with_extension("dcm.part");
    obj.write_to_file(&tmp)
        .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("renaming to {}: {e}", dest.display())
    })
}

/// `Patient/Study/Series/<new-sop-uid>.dcm`, with every folder name built from
/// the **anonymized** values — a folder tree named after the original patient
/// would defeat the tool.
fn output_relative_path(
    item: &AnonymizeItem,
    engine: &Deidentifier,
    new_sop_uid: &str,
) -> String {
    let (patient_id, patient_name) = engine.replacement_identity();
    // Study and series descriptions are descriptors the profile removes, so the
    // folder names fall back to the (already replaced) UIDs rather than leaking
    // a description the object itself no longer carries.
    let parts = PathParts {
        patient_id: &patient_id,
        patient_name: &patient_name,
        study_date: "",
        study_description: "",
        study_uid: &item.study_uid,
        modality: &item.modality,
        series_description: "",
        series_uid: &item.series_uid,
    };
    let mut dirs = relative_dirs(OUTPUT_LAYOUT, &parts);
    dirs.push(format!("{}.dcm", sanitize_or(new_sop_uid, &item.sop_uid)));
    dirs.join("/")
}

/// Map every selected instance to its file in the archive.
fn resolve_originals(
    backend: &Arc<dyn DicomBackend>,
    items: &[AnonymizeItem],
) -> Result<std::collections::HashMap<String, PathBuf>, String> {
    let mut map = std::collections::HashMap::new();
    let mut seen_series = std::collections::HashSet::new();
    for item in items {
        if !seen_series.insert((item.study_uid.clone(), item.series_uid.clone())) {
            continue;
        }
        let Some(paths) = backend.local_series_paths(&item.study_uid, &item.series_uid) else {
            return Err(
                "this connection does not store its instances as local files, so the \
                 originals cannot be replaced"
                    .to_owned(),
            );
        };
        for (sop, path) in paths {
            map.insert(sop, path);
        }
    }
    for item in items {
        if !map.contains_key(&item.sop_uid) {
            return Err(format!(
                "instance {} was not found in the archive index; refresh the \
                 connection and try again",
                item.sop_uid
            ));
        }
    }
    Ok(map)
}

/// A folder beside the chosen archive to stage the anonymized files in.
fn staging_dir(zip_path: &Path) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("dicom-browser-anon-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "creating a staging folder for {}: {e}",
            zip_path.display()
        )
    })?;
    Ok(dir)
}
