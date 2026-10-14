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

use crate::backend::DicomBackend;
use crate::backend::zip_writer::{ZipEntry, ZipResult, run_zip};
use crate::config::StoreLayout;
use crate::dicomhelper::deident::{
    DatePolicy, DefaceOutcome, DefaceSummary, DeidReport, Deidentifier, JobMode, RetainUids,
    RunAudit, RunReport, UidMapper, UidMode, UidSource,
};
use crate::dicomhelper::store_layout::{PathParts, relative_dirs, sanitize, sanitize_or};
use crate::dicomhelper::write::write_atomic;
use crate::model::deface::DefaceJob;
use crate::ui::anonymize_tab::{AnonMsg, AnonymizeItem, AnonymizeRequest, Destination};

use super::types::{Rewrite, RewriteTargets, TaskResult};

/// Layout used for a folder or zip destination — the same one the ZIP export
/// produces, so an anonymized folder looks like every other export.
const OUTPUT_LAYOUT: StoreLayout = StoreLayout::PatientStudySeries;

pub(super) fn run_anonymize_worker(
    backend: Arc<dyn DicomBackend>,
    browser_id: u64,
    request: AnonymizeRequest,
    rewrite_targets: RewriteTargets,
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
    let engine = match build_engine(
        &request.config,
        request.earliest_study_date.as_deref(),
        &request.patient_id,
        request.deface.clone(),
    ) {
        Ok(engine) => engine,
        Err(e) => {
            fail(e);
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
    run.mode = engine.mode();
    if let Some(job) = engine.deface_job() {
        run.deface = Some(DefaceSummary::new(
            job,
            engine
                .deface_method_codes()
                .into_iter()
                .map(|(value, meaning)| (value.to_owned(), meaning.to_owned()))
                .collect(),
        ));
    }
    let mut zip_entries: Vec<ZipEntry> = Vec::new();
    // Files a *replace* run removed or wrote, and the SOP UIDs involved, for
    // the targeted re-index afterwards.
    let mut rewritten_paths: Vec<PathBuf> = Vec::new();
    let mut rewritten_sops: std::collections::HashSet<String> = Default::default();

    for (idx, item) in request.items.iter().enumerate() {
        match anonymize_one(&engine, item, out_root.as_deref(), originals.as_ref()) {
            Ok(outcome) => {
                if let Some((original, written)) = &outcome.replaced {
                    rewritten_paths.push(original.clone());
                    if written != original {
                        rewritten_paths.push(written.clone());
                    }
                    rewritten_sops.insert(item.sop_uid.clone());
                    rewritten_sops.insert(outcome.report.new_sop_uid.clone());
                }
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
                if e.starts_with(DEFACE_FAILURE)
                    && let Some(deface) = run.deface.as_mut()
                {
                    deface.failed += 1;
                }
                run.add_failure(item.sop_uid.clone(), e.clone());
                let _ = tab_tx.send(AnonMsg::InstanceError {
                    series_uid: item.series_uid.clone(),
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

    run.destination = match &request.destination {
        Destination::ReplaceOriginals => "the source folder".to_owned(),
        Destination::Folder(root) => root.display().to_string(),
        Destination::Zip(dest) => dest.display().to_string(),
    };

    // ── A Strict run's report goes with the output ───────────────────────
    // Into the folder, or into the zip as one more entry — without being
    // asked. Strict never replaces the originals, so there is always a root.
    let strict_pdf = engine.config().is_strict().then(|| strict_report(&mut run));
    if let (Some(report), Some(root)) = (&strict_pdf, out_root.as_deref()) {
        let entries = zip_dest.is_some().then_some(&mut zip_entries);
        place_strict_report(&mut run, report, root, entries);
    }

    // ── Zip, if that is the destination ───────────────────────────────────
    if let Some(dest) = zip_dest {
        let (zip_tx, zip_rx) = std::sync::mpsc::channel::<ZipResult>();
        run_zip(zip_entries, dest, zip_tx, notify);
        // `run_zip` is synchronous here, so its messages are all waiting.
        let mut zip_error = None;
        while let Ok(msg) = zip_rx.try_recv() {
            if let ZipResult::Error(e) = msg {
                zip_error = Some(e);
            }
        }
        // The staged copies are in the archive now, or the archive failed:
        // either way they must not stay behind in the temp folder.
        if let Some(stage) = &out_root {
            let _ = std::fs::remove_dir_all(stage);
        }
        if let Some(e) = zip_error {
            // The report must not be lost with the archive.
            let saved = strict_pdf
                .as_ref()
                .and_then(|(name, bytes)| save_report_fallback(name, bytes).ok())
                .map(|path| format!(" The run report was saved to {}.", path.display()))
                .unwrap_or_default();
            fail(format!("writing the archive: {e}.{saved}"));
            return;
        }
    }

    // Replacing rewrote the archive under the browser's feet: the index still
    // holds the original patient name and id until it learns otherwise, so it
    // is updated before the job reports done (plan-33 §9.3) — by re-indexing
    // exactly the files the run touched, not by rescanning the folder
    // (plan-56 §2).
    if matches!(request.destination, Destination::ReplaceOriginals) {
        let rewrite = rewrite_targets.reindex.as_deref().map(|store| {
            let (updates, touched) =
                super::attr_edit::gather_rewrite(store, &rewrite_targets.targets, &rewritten_paths);
            Box::new(Rewrite {
                updates,
                touched,
                sops: rewritten_sops,
            })
        });
        let _ = task_tx.send(TaskResult::AnonymizeDone {
            browser_id,
            written: run.instances_written,
            failed: run.instances_failed,
            rewrite,
        });
    }

    let _ = tab_tx.send(AnonMsg::Done {
        report: Box::new(run),
    });
    notify();
}

/// Stamp the Strict run's report with who ran it, where and when, and render
/// it. Returns the PDF's file name and bytes.
fn strict_report(run: &mut RunReport) -> (String, Vec<u8>) {
    let now = chrono::Local::now();
    run.audit = Some(RunAudit {
        operator: crate::os_identity::operator_name(),
        workstation: crate::os_identity::workstation_name(),
        finished: now.format("%Y-%m-%d %H:%M:%S %:z").to_string(),
    });
    let name = now
        .format("deidentification-report_%Y%m%d-%H%M%S.pdf")
        .to_string();
    (name, run.to_pdf())
}

/// Where a Strict report goes when the output cannot take it: the
/// configuration folder, so the evidence of a run is never lost.
fn save_report_fallback(name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let path = crate::config::config_dir()
        .join("deidentification-reports")
        .join(name);
    let written = write_new_file(&path, bytes)?;
    log::info!("de-identification report saved to {}", written.display());
    Ok(written)
}

/// Put a Strict run's report into the output: into the folder, or into the
/// zip's staging folder with an entry for the archive. Records where it went
/// in `run.saved_pdf`; the configuration folder catches a failure.
fn place_strict_report(
    run: &mut RunReport,
    report: &(String, Vec<u8>),
    out_root: &Path,
    zip_entries: Option<&mut Vec<ZipEntry>>,
) {
    let (name, bytes) = report;
    run.saved_pdf = Some(match write_new_file(&out_root.join(name), bytes) {
        Ok(written) => {
            let file_name = written
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| name.clone());
            match zip_entries {
                Some(entries) => {
                    entries.push(ZipEntry {
                        archive_path: file_name.clone(),
                        source: written,
                    });
                    Ok(format!("{file_name} in {}", run.destination))
                }
                None => Ok(written.display().to_string()),
            }
        }
        Err(e) => match save_report_fallback(name, bytes) {
            Ok(path) => Ok(format!(
                "{} (the output could not take it: {e})",
                path.display()
            )),
            Err(e2) => Err(format!("{e}; {e2}")),
        },
    });
}

/// Write `bytes` to `path`, or beside it with a counter when a file of that
/// name already exists — a report is never overwritten. Returns the path
/// actually written.
fn write_new_file(path: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let mut candidate = path.to_path_buf();
    let mut n = 2;
    while candidate.exists() {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        candidate = path.with_file_name(format!("{stem}-{n}.pdf"));
        n += 1;
    }
    let tmp = candidate.with_extension("pdf.part");
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &candidate).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", candidate.display())
    })?;
    Ok(candidate)
}

/// Prefix of the error an instance fails with when the defacing stage refused
/// it; the run report counts those apart.
const DEFACE_FAILURE: &str = crate::dicomhelper::deident::report::DEFACE_PREFIX;

/// One engine for a job. `ShiftToAnchor` needs the scope's earliest study date
/// and `ShiftRandom` the patient id; neither is knowable from one object, so
/// the date policy is resolved once here and every instance shares it.
fn build_engine(
    config: &crate::dicomhelper::deident::DeidConfig,
    earliest_study_date: Option<&str>,
    patient_id: &str,
    deface: Option<DefaceJob>,
) -> Result<Deidentifier, String> {
    let uids: Arc<dyn UidSource> = match &config.uids {
        UidMode::Retain => Arc::new(RetainUids),
        UidMode::Remap { seed: Some(seed) } => Arc::new(UidMapper::new(seed.clone())),
        UidMode::Remap { seed: None } => Arc::new(UidMapper::random_seed()),
    };
    let seed = match &config.uids {
        UidMode::Remap { seed: Some(seed) } => seed.clone(),
        _ => patient_id.to_owned(),
    };
    let dates = DatePolicy::resolve(config.dates, earliest_study_date, &seed, patient_id);
    // The tab disables the run button while a rule fails to parse, so this is
    // a belt-and-braces path; report it rather than running a job that
    // quietly ignores a rule the operator wrote.
    Deidentifier::new(config.clone(), uids, dates)
        .map_err(|errors| {
            format!(
                "rules do not parse: {}",
                errors
                    .iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        })?
        // The tab disables the run while defacing meets Retain UIDs; this is
        // the engine refusing it anyway.
        .with_deface(deface)
}

/// Run the job's engine on one retrieved instance and report what it would
/// change, with values (plan-56 §5). Writes nothing.
pub(super) fn run_preview(request: crate::ui::anonymize_tab::PreviewRequest, ctx: egui::Context) {
    use crate::dicomhelper::dicom_file::build_tree;
    use crate::ui::anonymize_tab::PreviewOutcome;

    let _guard = Arc::clone(&request.temp_guard);
    let result = (|| {
        let engine = build_engine(
            &request.config,
            request.earliest_study_date.as_deref(),
            &request.patient_id,
            request.deface.clone(),
        )?;
        let mut obj = crate::dicomhelper::open::open_lenient(&request.item.path)
            .map_err(|e| format!("open {}: {e}", request.item.path.display()))?;
        let before = build_tree(&obj);
        let report = engine.apply(&mut obj);
        let after = build_tree(&obj);
        let mut notes = report.notes;
        if let Some(why) = &report.refused {
            notes.push(format!("the run would not write this object: {why}"));
        }
        // The preview lists attributes, not pixels; say what defacing did.
        match &report.deface {
            DefaceOutcome::NotApplicable => {}
            DefaceOutcome::Failed(why) => notes.push(format!("defacing would refuse it: {why}")),
            other => notes.push(format!("defacing: {other:?}")),
        }
        Ok(PreviewOutcome {
            lines: crate::dicomhelper::diff::change_lines(&before, &after),
            notes,
        })
    })();
    let _ = request.tx.send(result);
    ctx.request_repaint();
}

/// The defacing header pass (plan-57 §4.2): classify every retrieved instance
/// and read the REGs in the scope, without decoding any pixels.
pub(super) fn run_header_scan(
    request: crate::ui::anonymize_tab::HeaderScanRequest,
    ctx: egui::Context,
) {
    let _guard = Arc::clone(&request.temp_guard);
    let scan = super::deface_coverage::scan_headers(&request.items);
    let _ = request.tx.send(scan);
    ctx.request_repaint();
}

/// Which objects outside the scope reference instances in it (plan-56 §4).
/// Asks the folder connection's reference index once per instance.
pub(super) fn run_ref_check(
    references: Arc<dyn crate::backend::references::ReferenceQueryable>,
    request: crate::ui::anonymize_tab::RefCheckRequest,
    ctx: egui::Context,
) {
    let in_scope: std::collections::HashSet<&str> =
        request.sops.iter().map(String::as_str).collect();
    let mut found: Vec<(String, String, String)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = Default::default();
    let mut error = None;
    for sop in &request.sops {
        match references.references_to(sop) {
            Ok(refs) => {
                for r in refs {
                    if in_scope.contains(r.from_sop_instance_uid.as_str())
                        || !seen.insert(r.from_sop_instance_uid.clone())
                    {
                        continue;
                    }
                    let via = if r.sequence_name.is_empty() {
                        r.sequence_tag.clone()
                    } else {
                        r.sequence_name.clone()
                    };
                    found.push((r.from_sop_instance_uid, r.modality, via));
                }
            }
            Err(e) => {
                error = Some(e.to_string());
                break;
            }
        }
    }
    let _ = request.tx.send(match error {
        Some(e) => Err(e),
        None => Ok(found),
    });
    ctx.request_repaint();
}

/// What one instance produced.
struct Outcome {
    report: DeidReport,
    /// Archive-relative path of the written file, for the zip writer. `None`
    /// when the file replaced an original.
    relative: Option<String>,
    /// `(original, written)` when the file replaced an original.
    replaced: Option<(PathBuf, PathBuf)>,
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
    // An object the defacing stage refused is not written — neither as it was
    // nor half-done (plan-57 §3.2).
    if let DefaceOutcome::Failed(why) = &report.deface {
        return Err(format!("{DEFACE_FAILURE}{why}"));
    }
    // Nor one the engine could not finish cleanly, or a check of the Strict
    // preset refused.
    if let Some(why) = &report.refused {
        return Err(format!(
            "{}{why}",
            crate::dicomhelper::deident::report::REFUSED_PREFIX
        ));
    }

    match (out_root, originals) {
        // Replace. With new UIDs the file is renamed (a file named after a UID
        // it no longer contains is wrong); with Retain UIDs the name is
        // unchanged and this is an overwrite. The new version is written to a
        // temp file first, so a crash cannot leave a truncated file where a
        // valid one was; the original then goes to the **recycle bin**, so a
        // bulk change can be undone from the OS (plan-56 decision 3).
        (None, Some(map)) => {
            let original = map
                .get(&item.sop_uid)
                .ok_or_else(|| "no archive path for this instance".to_owned())?;
            let dir = original
                .parent()
                .ok_or_else(|| format!("{} has no parent folder", original.display()))?;
            // A kept SOP UID keeps its file name, whatever it is; a new one
            // names the file after itself (plan-56 decision 2).
            let final_path = if report.new_sop_uid == item.sop_uid {
                original.clone()
            } else {
                dir.join(format!("{}.dcm", sanitize(&report.new_sop_uid)))
            };
            replace_via_recycle_bin(&obj, original, &final_path)?;
            Ok(Outcome {
                report,
                relative: None,
                replaced: Some((original.clone(), final_path)),
            })
        }
        (Some(root), _) => {
            let relative = output_relative_path(item, engine, &obj, &report.new_sop_uid);
            let dest = root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("creating {}: {e}", parent.display()))?;
            }
            write_atomic(&obj, &dest)?;
            Ok(Outcome {
                report,
                relative: Some(relative),
                replaced: None,
            })
        }
        (None, None) => Err("no destination".to_owned()),
    }
}

/// Write `obj` to `<final>.dcm.part`, move `original` to the recycle bin, then
/// rename the part file into place. If the original cannot be moved, nothing
/// is overwritten: the part file is removed and the instance fails.
fn replace_via_recycle_bin(
    obj: &dicom_object::DefaultDicomObject,
    original: &Path,
    final_path: &Path,
) -> Result<(), String> {
    replace_discarding(obj, original, final_path, &|p| {
        trash::delete(p).map_err(|e| e.to_string())
    })
}

/// [`replace_via_recycle_bin`] with the discard step passed in, so a test can
/// use a folder instead of the machine's recycle bin.
fn replace_discarding(
    obj: &dicom_object::DefaultDicomObject,
    original: &Path,
    final_path: &Path,
    discard: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let part = final_path.with_extension("dcm.part");
    obj.write_to_file(&part)
        .map_err(|e| format!("writing {}: {e}", part.display()))?;
    if let Err(e) = discard(original) {
        let _ = std::fs::remove_file(&part);
        return Err(format!(
            "moving {} to the recycle bin failed ({e}); the original was left in place",
            original.display()
        ));
    }
    std::fs::rename(&part, final_path).map_err(|e| {
        format!(
            "the original is in the recycle bin, but renaming {} to {} failed: {e}",
            part.display(),
            final_path.display()
        )
    })
}

/// `Patient/Study/Series/<new-sop-uid>.dcm`.
///
/// De-identify: every folder name built from the **anonymized** values — a
/// folder tree named after the original patient would defeat the tool.
/// Modify: from the written object itself, so the folders say what the files
/// now say.
fn output_relative_path(
    item: &AnonymizeItem,
    engine: &Deidentifier,
    obj: &dicom_object::DefaultDicomObject,
    new_sop_uid: &str,
) -> String {
    let mut dirs = if engine.mode() == JobMode::Modify {
        let text = |g: u16, e: u16| {
            obj.element(dicom_core::Tag(g, e))
                .ok()
                .and_then(|el| el.to_str().ok().map(|s| s.trim().to_owned()))
                .unwrap_or_default()
        };
        let (patient_id, patient_name) = (text(0x0010, 0x0020), text(0x0010, 0x0010));
        let (study_date, study_description) = (text(0x0008, 0x0020), text(0x0008, 0x1030));
        let (study_uid, series_uid) = (text(0x0020, 0x000D), text(0x0020, 0x000E));
        let series_description = text(0x0008, 0x103E);
        let parts = PathParts {
            patient_id: &patient_id,
            patient_name: &patient_name,
            study_date: &study_date,
            study_description: &study_description,
            study_uid: &study_uid,
            modality: &item.modality,
            series_description: &series_description,
            series_uid: &series_uid,
        };
        relative_dirs(OUTPUT_LAYOUT, &parts)
    } else {
        let (patient_id, patient_name) = engine.replacement_identity();
        // Study and series descriptions are descriptors the profile removes,
        // so the folder names fall back to the (already replaced) UIDs rather
        // than leaking a description the object itself no longer carries.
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
        relative_dirs(OUTPUT_LAYOUT, &parts)
    };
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
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("creating a staging folder for {}: {e}", zip_path.display()))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::{DataElement, Tag, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    /// Into a folder, the report is a file in it; into a zip, it is also an
    /// entry at the archive's root.
    #[test]
    fn strict_report_goes_with_the_output() {
        let dir = std::env::temp_dir().join(format!("anon_place_{}", uuid::Uuid::new_v4()));
        let report = ("report.pdf".to_owned(), b"%PDF-".to_vec());

        let mut run = RunReport::default();
        run.destination = dir.display().to_string();
        place_strict_report(&mut run, &report, &dir, None);
        assert!(dir.join("report.pdf").exists());
        assert!(matches!(&run.saved_pdf, Some(Ok(p)) if p.ends_with("report.pdf")));

        let mut entries = Vec::new();
        let mut zipped = RunReport::default();
        zipped.destination = "trial.zip".into();
        place_strict_report(&mut zipped, &report, &dir, Some(&mut entries));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].archive_path, "report-2.pdf", "never overwritten");
        assert!(matches!(&zipped.saved_pdf, Some(Ok(p)) if p == "report-2.pdf in trial.zip"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A report of the same name is never overwritten.
    #[test]
    fn reports_are_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("anon_report_{}", uuid::Uuid::new_v4()));
        let path = dir.join("report.pdf");
        let first = write_new_file(&path, b"one").unwrap();
        let second = write_new_file(&path, b"two").unwrap();
        assert_eq!(first, path);
        assert_eq!(second, dir.join("report-2.pdf"));
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert!(!dir.join("report.pdf.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn file(sop: &str, name: &str) -> dicom_object::DefaultDicomObject {
        let obj = InMemDicomObject::from_element_iter(vec![
            DataElement::new(Tag(0x0008, 0x0018), VR::UI, sop),
            DataElement::new(Tag(0x0010, 0x0010), VR::PN, name),
        ]);
        let meta = FileMetaTableBuilder::new()
            .transfer_syntax("1.2.840.10008.1.2.1")
            .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.2")
            .media_storage_sop_instance_uid(sop)
            .build()
            .unwrap();
        obj.with_exact_meta(meta)
    }

    fn temp() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("dcmb-replace-{}", uuid::Uuid::new_v4()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        (dir, bin)
    }

    fn to_bin(bin: PathBuf) -> impl Fn(&Path) -> Result<(), String> {
        move |p: &Path| {
            std::fs::rename(p, bin.join(p.file_name().unwrap())).map_err(|e| e.to_string())
        }
    }

    fn name_in(path: &Path) -> String {
        let obj = dicom_object::open_file(path).unwrap();
        obj.element(Tag(0x0010, 0x0010))
            .unwrap()
            .to_str()
            .unwrap()
            .trim()
            .to_owned()
    }

    /// Kept UID: the same path holds the new version, the old one is in the bin.
    #[test]
    fn replacing_in_place_keeps_the_original_in_the_bin() {
        let (dir, bin) = temp();
        let original = dir.join("RS.whatever.dcm");
        file("1.2.3", "OLD^NAME").write_to_file(&original).unwrap();

        replace_discarding(
            &file("1.2.3", "NEW^NAME"),
            &original,
            &original,
            &to_bin(bin.clone()),
        )
        .unwrap();
        assert_eq!(name_in(&original), "NEW^NAME");
        assert_eq!(name_in(&bin.join("RS.whatever.dcm")), "OLD^NAME");
        assert!(!dir.join("RS.whatever.dcm.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// New UID: the file is renamed after it, the original is in the bin.
    #[test]
    fn replacing_with_a_new_uid_renames_the_file() {
        let (dir, bin) = temp();
        let original = dir.join("1.2.3.dcm");
        file("1.2.3", "OLD^NAME").write_to_file(&original).unwrap();
        let renamed = dir.join("2.25.9.dcm");

        replace_discarding(
            &file("2.25.9", "NEW^NAME"),
            &original,
            &renamed,
            &to_bin(bin.clone()),
        )
        .unwrap();
        assert!(!original.exists());
        assert_eq!(name_in(&renamed), "NEW^NAME");
        assert_eq!(name_in(&bin.join("1.2.3.dcm")), "OLD^NAME");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When the original cannot go to the bin, nothing is overwritten.
    #[test]
    fn a_failed_discard_leaves_the_original_untouched() {
        let (dir, _bin) = temp();
        let original = dir.join("1.2.3.dcm");
        file("1.2.3", "OLD^NAME").write_to_file(&original).unwrap();

        let err = replace_discarding(&file("1.2.3", "NEW^NAME"), &original, &original, &|_| {
            Err("no recycle bin here".to_owned())
        })
        .unwrap_err();
        assert!(err.contains("left in place"), "{err}");
        assert_eq!(name_in(&original), "OLD^NAME");
        assert!(
            !dir.join("1.2.3.dcm.part").exists(),
            "the part file is cleaned up"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
