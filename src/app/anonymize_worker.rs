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

use dicom_object::InMemDicomObject;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use crate::backend::DicomBackend;
use crate::backend::zip_writer::{ZipEntry, ZipResult, run_zip_with};
use crate::config::StoreLayout;
use crate::dicomhelper::deident::report_dicom::{self, ReportInstance};
use crate::dicomhelper::deident::{
    DatePolicy, DefaceOutcome, DefaceSummary, DeidReport, Deidentifier, JobMode, NotWritten,
    RetainUids, RunAudit, RunReport, UidMapper, UidMode, UidSource,
};
use crate::dicomhelper::store_layout::{PathParts, relative_dirs, sanitize, sanitize_or};
use crate::dicomhelper::write::write_atomic;
use crate::model::deface::DefaceJob;
use crate::ui::anonymize_tab::{
    AnonMsg, AnonymizeItem, AnonymizeRequest, Destination, ReportInstanceView,
};

use super::types::{Rewrite, RewriteTargets, TaskResult};
use dicom_dictionary_std::tags;

/// Layout used for a folder or zip destination — the same one the ZIP export
/// produces, so an anonymized folder looks like every other export.
const OUTPUT_LAYOUT: StoreLayout = StoreLayout::PatientStudySeries;

/// Record a folder or zip run as exported to `destination`: each original,
/// de-identified, written (`ok`) or not, and nothing if `archived` is false
/// (the zip failed, so nothing usable left).
fn audit_exports(destination: &Path, originals: &[(PathBuf, bool)], archived: bool) {
    for (source, ok) in originals {
        crate::backend::auditing_backend::audit_export(destination, source, true, *ok && archived);
    }
}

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
    // Per (new) study, in the order the studies first appear, what its report
    // instance is built from (plan-64 §4).
    let mut studies: Vec<StudySources> = Vec::new();
    // The originals of what a folder or zip run wrote (or failed to), for
    // the Export audit (plan-70 decision 8: it names the source patient).
    // Replacing the originals exports nothing.
    let mut exported: Vec<(PathBuf, bool)> = Vec::new();

    for (idx, item) in request.items.iter().enumerate() {
        let result = anonymize_one(&engine, item, out_root.as_deref(), originals.as_ref());
        if out_root.is_some() {
            exported.push((item.path.clone(), result.is_ok()));
        }
        match result {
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
                add_study_source(&mut studies, outcome.written);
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
                if matches!(e, NotWritten::Defacing(_))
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
    // And as an Encapsulated PDF instance in each study, so it also travels
    // where only DICOM goes (plan-64). Before the zip is built, so the
    // instances end up in it.
    let strict_pdf = engine.config().is_strict().then(|| strict_report(&mut run));
    let mut report_view = None;
    if let (Some(report), Some(root)) = (&strict_pdf, out_root.as_deref()) {
        let entries = zip_dest.is_some().then_some(&mut zip_entries);
        place_strict_report(&mut run, &report.name, &report.pdf, root, entries);
        let entries = zip_dest.is_some().then_some(&mut zip_entries);
        report_view = place_report_instances(&mut run, &engine, report, &studies, root, entries);
    }

    // ── Zip, if that is the destination ───────────────────────────────────
    if let Destination::Folder(root) = &request.destination {
        audit_exports(root, &exported, true);
    }
    if let Some(dest) = zip_dest {
        let (zip_tx, zip_rx) = std::sync::mpsc::channel::<ZipResult>();
        // The entries are de-identified copies: the originals are recorded
        // below instead.
        run_zip_with(zip_entries, dest.clone(), false, zip_tx, notify);
        // `run_zip` is synchronous here, so its messages are all waiting.
        let mut zip_error = None;
        while let Ok(msg) = zip_rx.try_recv() {
            if let ZipResult::Error(e) = msg {
                zip_error = Some(e);
            }
        }
        audit_exports(&dest, &exported, zip_error.is_none());
        // The report instance the tab shows outlives the stage in the tab's
        // temp folder, so *View DICOM attributes* on its preview still finds
        // a file while the tab is open.
        if let Some(view) = report_view.as_mut() {
            let kept = request
                .temp_guard
                .path
                .join(view.path.file_name().unwrap_or_default());
            match std::fs::copy(&view.path, &kept) {
                Ok(_) => view.path = kept,
                Err(e) => log::warn!("keeping the report instance for the tab: {e}"),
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
                .and_then(|r| save_report_fallback(&r.name, &r.pdf).ok())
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
        report_instance: report_view.map(Box::new),
    });
    notify();
}

/// A Strict run's report, rendered.
struct StrictReport {
    /// File name of the loose PDF.
    name: String,
    /// The loose PDF.
    pdf: Vec<u8>,
    /// The PDF the report instances carry: no Destination line.
    embedded: Vec<u8>,
    /// When the run finished, as the report states it.
    finished: chrono::DateTime<chrono::Local>,
}

/// Stamp the Strict run's report with who ran it, where and when, and render
/// it, once for the loose file and once for the report instances.
fn strict_report(run: &mut RunReport) -> StrictReport {
    let now = chrono::Local::now();
    run.audit = Some(RunAudit {
        operator: crate::os_identity::operator_name(),
        workstation: crate::os_identity::workstation_name(),
        finished: now.format("%Y-%m-%d %H:%M:%S %:z").to_string(),
    });
    StrictReport {
        name: now
            .format("deidentification-report_%Y%m%d-%H%M%S.pdf")
            .to_string(),
        pdf: run.to_pdf(),
        embedded: run.to_pdf_embedded(),
        finished: now,
    }
}

/// A written Strict instance, as its study's report instance needs it.
struct WrittenInstance {
    /// Its (new) StudyInstanceUID.
    study_uid: String,
    /// Its de-identified Patient/Study/identity attributes, taken after
    /// `engine.apply`.
    header: InMemDicomObject,
    /// `(SOP Class UID, SOP Instance UID)` as written.
    sop: (String, String),
    /// An image instance, by [`is_image`].
    image: bool,
}

/// What one study's report instance is built from.
struct StudySources {
    study_uid: String,
    /// The header of the study's first written instance.
    header: InMemDicomObject,
    /// The study's written image instances, for Referenced Image Sequence.
    images: Vec<(String, String)>,
    /// Its other written instances, for Referenced Instance Sequence.
    instances: Vec<(String, String)>,
}

/// File `written` under its study: the first instance of a study gives the
/// header, every one adds its reference.
fn add_study_source(studies: &mut Vec<StudySources>, written: Option<WrittenInstance>) {
    let Some(written) = written else {
        return;
    };
    let idx = match studies
        .iter()
        .position(|s| s.study_uid == written.study_uid)
    {
        Some(idx) => idx,
        None => {
            studies.push(StudySources {
                study_uid: written.study_uid,
                header: written.header,
                images: Vec::new(),
                instances: Vec::new(),
            });
            studies.len() - 1
        }
    };
    let study = &mut studies[idx];
    if written.image {
        study.images.push(written.sop);
    } else {
        study.instances.push(written.sop);
    }
}

/// An instance of an image IOD: one that carries pixel data (the Image Pixel
/// module, or its float variants). Decided on the object, not by SOP class,
/// so no class list can go stale and a non-image never lands among images.
fn is_image(obj: &InMemDicomObject) -> bool {
    [
        tags::PIXEL_DATA,
        tags::FLOAT_PIXEL_DATA,
        tags::DOUBLE_FLOAT_PIXEL_DATA,
    ]
    .into_iter()
    .any(|tag| obj.element_opt(tag).ok().flatten().is_some())
}

/// Write one report instance per study into the output, in the study's folder
/// (`Patient/Study/DOC_<series>/<sop>.dcm`), with a zip entry when zipping.
/// Records the result in `run.saved_dicom`. A failure here is not fatal: the
/// loose PDF is the evidence (plan-64 decision 5). Returns the first instance
/// written, for the tab to show; the others carry the same PDF.
fn place_report_instances(
    run: &mut RunReport,
    engine: &Deidentifier,
    report: &StrictReport,
    studies: &[StudySources],
    out_root: &Path,
    mut zip_entries: Option<&mut Vec<ZipEntry>>,
) -> Option<ReportInstanceView> {
    if studies.is_empty() {
        return None;
    }
    let mut first = None;
    let mut stored = 0;
    let mut errors = Vec::new();
    for study in studies {
        let written = report_dicom::build_report_instance(&ReportInstance {
            pdf: &report.embedded,
            header: &study.header,
            finished: report.finished,
            referenced_images: &study.images,
            referenced_instances: &study.instances,
        })
        .and_then(|obj| {
            let sop = text_of(&obj, 0x0008, 0x0018);
            let mut dirs = output_dirs(engine, &obj, "DOC");
            dirs.push(format!("{}.dcm", sanitize(&sop)));
            let relative = dirs.join("/");
            let dest = out_root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("creating {}: {e}", parent.display()))?;
            }
            write_atomic(&obj, &dest)?;
            Ok((relative, dest, obj))
        });
        match written {
            Ok((relative, dest, obj)) => {
                stored += 1;
                if first.is_none() {
                    first = Some(ReportInstanceView {
                        path: dest.clone(),
                        obj,
                    });
                }
                if let Some(entries) = zip_entries.as_deref_mut() {
                    entries.push(ZipEntry {
                        archive_path: relative,
                        source: dest,
                    });
                }
            }
            Err(e) => {
                log::warn!(
                    "de-identification report instance for study {}: {e}",
                    study.study_uid
                );
                errors.push(e);
            }
        }
    }
    let n_studies = |n: usize| {
        if n == 1 {
            "1 study".to_owned()
        } else {
            format!("{n} studies")
        }
    };
    run.saved_dicom = Some(if errors.is_empty() {
        Ok(format!("in {}", n_studies(stored)))
    } else {
        Err(format!(
            "{} of {}: {}",
            n_studies(errors.len()),
            studies.len(),
            errors.join("; ")
        ))
    });
    first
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
    name: &str,
    bytes: &[u8],
    out_root: &Path,
    zip_entries: Option<&mut Vec<ZipEntry>>,
) {
    run.saved_pdf = Some(match write_new_file(&out_root.join(name), bytes) {
        Ok(written) => {
            let file_name = written
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| name.to_owned());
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
    /// What the study's report instance needs from this instance; only for a
    /// written Strict instance.
    written: Option<WrittenInstance>,
}

fn anonymize_one(
    engine: &Deidentifier,
    item: &AnonymizeItem,
    out_root: Option<&Path>,
    originals: Option<&std::collections::HashMap<String, PathBuf>>,
) -> Result<Outcome, NotWritten> {
    let mut obj = crate::dicomhelper::open::open_lenient(&item.path)
        .map_err(|e| NotWritten::Unreadable(format!("open {}: {e}", item.path.display())))?;
    let report = engine.apply(&mut obj);
    // An object the defacing stage refused is not written — neither as it was
    // nor half-done (plan-57 §3.2).
    if let DefaceOutcome::Failed(why) = &report.deface {
        return Err(NotWritten::Defacing(why.clone()));
    }
    // Nor one the engine could not finish cleanly, or a check of the Strict
    // preset refused.
    if let Some(why) = &report.refused {
        return Err(NotWritten::Refused(why.clone()));
    }
    write_out(engine, item, obj, report, out_root, originals).map_err(NotWritten::Unwritable)
}

/// Write a de-identified object to its destination: replaced in place, or
/// under `out_root`. Every error here is a write failure.
fn write_out(
    engine: &Deidentifier,
    item: &AnonymizeItem,
    obj: dicom_object::DefaultDicomObject,
    report: crate::dicomhelper::deident::DeidReport,
    out_root: Option<&Path>,
    originals: Option<&std::collections::HashMap<String, PathBuf>>,
) -> Result<Outcome, String> {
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
                written: None,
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
            let study_uid = text_of(&obj, 0x0020, 0x000D);
            let written =
                (engine.config().is_strict() && !study_uid.is_empty()).then(|| WrittenInstance {
                    study_uid,
                    header: report_dicom::study_header(&obj),
                    sop: (text_of(&obj, 0x0008, 0x0016), text_of(&obj, 0x0008, 0x0018)),
                    image: is_image(&obj),
                });
            Ok(Outcome {
                report,
                relative: Some(relative),
                replaced: None,
                written,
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
fn output_relative_path(
    item: &AnonymizeItem,
    engine: &Deidentifier,
    obj: &dicom_object::DefaultDicomObject,
    new_sop_uid: &str,
) -> String {
    let mut dirs = output_dirs(engine, obj, &item.modality);
    dirs.push(format!("{}.dcm", sanitize_or(new_sop_uid, &item.sop_uid)));
    dirs.join("/")
}

/// The `Patient/Study/Series` folders of a written object, shared by the
/// instances and the report instances that go next to them.
///
/// De-identify: every folder name built from the **anonymized** values — a
/// folder tree named after the original patient would defeat the tool.
/// Modify: from the written object itself, so the folders say what the files
/// now say.
fn output_dirs(engine: &Deidentifier, obj: &InMemDicomObject, modality: &str) -> Vec<String> {
    let text = |g: u16, e: u16| text_of(obj, g, e);
    let (study_uid, series_uid) = (text(0x0020, 0x000D), text(0x0020, 0x000E));
    if engine.mode() == JobMode::Modify {
        let (patient_id, patient_name) = (text(0x0010, 0x0020), text(0x0010, 0x0010));
        let (study_date, study_description) = (text(0x0008, 0x0020), text(0x0008, 0x1030));
        let series_description = text(0x0008, 0x103E);
        let parts = PathParts {
            patient_id: &patient_id,
            patient_name: &patient_name,
            study_date: &study_date,
            study_description: &study_description,
            study_uid: &study_uid,
            modality,
            series_description: &series_description,
            series_uid: &series_uid,
        };
        relative_dirs(OUTPUT_LAYOUT, &parts)
    } else {
        let (patient_id, patient_name) = engine.replacement_identity();
        // Study and series descriptions are descriptors the profile removes,
        // so the folder names fall back to the UIDs — the written, already
        // replaced ones — rather than leaking a description the object itself
        // no longer carries.
        let parts = PathParts {
            patient_id: &patient_id,
            patient_name: &patient_name,
            study_date: "",
            study_description: "",
            study_uid: &study_uid,
            modality,
            series_description: "",
            series_uid: &series_uid,
        };
        relative_dirs(OUTPUT_LAYOUT, &parts)
    }
}

/// A top-level text attribute of `obj`, trimmed; empty when absent.
fn text_of(obj: &InMemDicomObject, group: u16, element: u16) -> String {
    obj.element(dicom_core::Tag(group, element))
        .ok()
        .and_then(|el| {
            el.to_str().ok().map(|s| {
                s.trim_matches(|c: char| c == '\0' || c.is_whitespace())
                    .to_owned()
            })
        })
        .unwrap_or_default()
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
    use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
    use dicom_object::{FileMetaTableBuilder, InMemDicomObject};

    /// Into a folder, the report is a file in it; into a zip, it is also an
    /// entry at the archive's root.
    #[test]
    fn strict_report_goes_with_the_output() {
        let dir = std::env::temp_dir().join(format!("anon_place_{}", uuid::Uuid::new_v4()));
        let (name, pdf) = ("report.pdf", b"%PDF-");

        let mut run = RunReport::default();
        run.destination = dir.display().to_string();
        place_strict_report(&mut run, name, pdf, &dir, None);
        assert!(dir.join("report.pdf").exists());
        assert!(matches!(&run.saved_pdf, Some(Ok(p)) if p.ends_with("report.pdf")));

        let mut entries = Vec::new();
        let mut zipped = RunReport::default();
        zipped.destination = "trial.zip".into();
        place_strict_report(&mut zipped, name, pdf, &dir, Some(&mut entries));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].archive_path, "report-2.pdf", "never overwritten");
        assert!(matches!(&zipped.saved_pdf, Some(Ok(p)) if p == "report-2.pdf in trial.zip"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const MARKER: &str = "ZQXMARKER";
    const CT: &str = "1.2.840.10008.5.1.4.1.1.2";
    const RTSTRUCT: &str = "1.2.840.10008.5.1.4.1.1.481.3";
    const FRAME: &str = "1.2.826.0.9.99";

    fn engine_for(strict: bool) -> Deidentifier {
        use crate::dicomhelper::deident::{DeidConfig, Preset, ReplaceMode};
        let mut config = if strict {
            DeidConfig::preset(Preset::Strict)
        } else {
            DeidConfig::default()
        };
        config.patient_id = ReplaceMode::Fixed("SUBJ-001".to_owned());
        // The fixtures' frame of reference has no face, as Body Part Examined
        // `CHEST` says.
        let deface = strict.then(|| {
            let mut job = DefaceJob::default();
            job.coverage.insert(
                FRAME.to_owned(),
                crate::model::deface::ForCoverage::NoFace { confirmed: false },
            );
            job
        });
        build_engine(&config, Some("20240115"), "PAT1", deface).unwrap()
    }

    /// A retrieved CT instance of `study`, its patient named after [`MARKER`].
    fn ct_item(dir: &Path, study: &str, n: usize) -> AnonymizeItem {
        // A 2×2 axial image of a region without a face, so Strict writes it.
        let pixels = [
            DataElement::new(tags::BODY_PART_EXAMINED, VR::CS, "CHEST"),
            DataElement::new(
                tags::IMAGE_POSITION_PATIENT,
                VR::DS,
                format!("0\\0\\{n}").as_str(),
            ),
            DataElement::new(tags::IMAGE_ORIENTATION_PATIENT, VR::DS, "1\\0\\0\\0\\1\\0"),
            DataElement::new(tags::FRAME_OF_REFERENCE_UID, VR::UI, FRAME),
            DataElement::new(tags::PIXEL_SPACING, VR::DS, "1\\1"),
            DataElement::new(tags::SAMPLES_PER_PIXEL, VR::US, PrimitiveValue::from(1_u16)),
            DataElement::new(tags::PHOTOMETRIC_INTERPRETATION, VR::CS, "MONOCHROME2"),
            DataElement::new(tags::ROWS, VR::US, PrimitiveValue::from(2_u16)),
            DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::from(2_u16)),
            DataElement::new(tags::BITS_ALLOCATED, VR::US, PrimitiveValue::from(16_u16)),
            DataElement::new(tags::BITS_STORED, VR::US, PrimitiveValue::from(16_u16)),
            DataElement::new(tags::HIGH_BIT, VR::US, PrimitiveValue::from(15_u16)),
            DataElement::new(
                tags::PIXEL_REPRESENTATION,
                VR::US,
                PrimitiveValue::from(0_u16),
            ),
            DataElement::new(
                tags::PIXEL_DATA,
                VR::OW,
                PrimitiveValue::U8(vec![0; 8].into()),
            ),
        ];
        instance_item(dir, study, n, (CT, "CT", "1"), pixels)
    }

    /// An RT Structure Set: an instance that is not an image.
    fn rs_item(dir: &Path, study: &str) -> AnonymizeItem {
        instance_item(dir, study, 1, (RTSTRUCT, "RTSTRUCT", "2"), [])
    }

    /// A retrieved instance of `study` of the given `(SOP class, modality,
    /// series suffix)`, its patient named after [`MARKER`].
    fn instance_item(
        dir: &Path,
        study: &str,
        n: usize,
        (class, modality, series_suffix): (&str, &str, &str),
        extra: impl IntoIterator<Item = DataElement<InMemDicomObject>>,
    ) -> AnonymizeItem {
        let series = format!("{study}.{series_suffix}");
        let sop = format!("{series}.{n}");
        let mut obj = InMemDicomObject::from_element_iter(vec![
            DataElement::new(tags::SOP_CLASS_UID, VR::UI, class),
            DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop.as_str()),
            DataElement::new(tags::STUDY_DATE, VR::DA, "20240115"),
            DataElement::new(tags::MODALITY, VR::CS, modality),
            DataElement::new(
                tags::PATIENT_NAME,
                VR::PN,
                format!("{MARKER}^Hans").as_str(),
            ),
            DataElement::new(tags::PATIENT_ID, VR::LO, format!("{MARKER}-7").as_str()),
            DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, study),
            DataElement::new(tags::SERIES_INSTANCE_UID, VR::UI, series.as_str()),
        ]);
        for element in extra {
            obj.put(element);
        }
        let meta = FileMetaTableBuilder::new()
            .transfer_syntax("1.2.840.10008.1.2.1")
            .media_storage_sop_class_uid(class)
            .media_storage_sop_instance_uid(sop.as_str())
            .build()
            .unwrap();
        let path = dir.join(format!("{sop}.dcm"));
        obj.with_exact_meta(meta).write_to_file(&path).unwrap();
        AnonymizeItem {
            study_uid: study.to_owned(),
            series_uid: series,
            modality: modality.to_owned(),
            sop_uid: sop,
            path,
        }
    }

    /// The worker's run, without the backend, the channels and the zip: every
    /// item through the engine into `out`, then the report and its instances.
    fn run_job(
        engine: &Deidentifier,
        items: &[AnonymizeItem],
        out: &Path,
        zip: bool,
    ) -> (RunReport, Vec<ZipEntry>, Option<StrictReport>) {
        let mut run = RunReport::default();
        let mut entries = Vec::new();
        let mut studies = Vec::new();
        for item in items {
            match anonymize_one(engine, item, Some(out), None) {
                Ok(outcome) => {
                    run.add(&outcome.report);
                    add_study_source(&mut studies, outcome.written);
                }
                Err(e) => run.add_failure(item.sop_uid.clone(), e),
            }
        }
        run.destination = format!("/data/{MARKER}_anon.zip");
        let report = engine.config().is_strict().then(|| strict_report(&mut run));
        if let Some(report) = &report {
            let e = zip.then_some(&mut entries);
            if let Some(view) = place_report_instances(&mut run, engine, report, &studies, out, e) {
                // What the tab previews is the first instance written, PDF and all.
                let pdf = crate::dicomhelper::encapsulated_doc::extract_pdf(&view.obj).unwrap();
                assert_eq!(pdf.bytes.as_slice(), report.embedded.as_slice());
                assert!(pdf.warnings.is_empty(), "{:?}", pdf.warnings);
                assert_eq!(pdf.burned_in_annotation, Some(false));
                let on_disk = dicom_object::open_file(&view.path).unwrap();
                assert_eq!(
                    text_of(&on_disk, 0x0008, 0x0018),
                    text_of(&view.obj, 0x0008, 0x0018)
                );
            }
        }
        (run, entries, report)
    }

    fn doc_files(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "dcm") {
                    let obj = dicom_object::open_file(&path).unwrap();
                    if text_of(&obj, 0x0008, 0x0060) == "DOC" {
                        found.push(path);
                    }
                }
            }
        }
        found.sort();
        found
    }

    fn contains(haystack: &[u8], needle: &str) -> bool {
        haystack
            .windows(needle.len())
            .any(|w| w == needle.as_bytes())
    }

    /// The embedded report and its instance never name the patient, which is
    /// what keeps `BurnedInAnnotation = NO` true (plan-64 §3).
    #[test]
    fn embedded_report_names_no_patient() {
        let (dir, _) = temp();
        let (src, out) = (dir.join("src"), dir.join("out"));
        std::fs::create_dir_all(&src).unwrap();
        let items = vec![ct_item(&src, "1.2.826.0.9.1", 1)];
        let (run, _, report) = run_job(&engine_for(true), &items, &out, false);
        let report = report.unwrap();
        assert_eq!(run.instances_written, 1, "{:?}", run.failures);
        assert!(
            contains(&report.pdf, MARKER),
            "the loose PDF names the destination, so the search is live"
        );
        assert!(!contains(&report.embedded, MARKER));
        let docs = doc_files(&out);
        assert_eq!(docs.len(), 1);
        let bytes = std::fs::read(&docs[0]).unwrap();
        assert!(!contains(&bytes, MARKER));
        // It references the written instance, never the original.
        assert!(!contains(&bytes, "1.2.826.0.9"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two studies: one report instance in each study's folder, with that
    /// study's (new) UID, referencing that study's written images in
    /// Referenced Image Sequence and its other instances in Referenced
    /// Instance Sequence; zipped, both are entries.
    #[test]
    fn report_instances_go_with_each_study() {
        let (dir, _) = temp();
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let items = vec![
            ct_item(&src, "1.2.826.0.9.1", 1),
            ct_item(&src, "1.2.826.0.9.1", 2),
            rs_item(&src, "1.2.826.0.9.1"),
            ct_item(&src, "1.2.826.0.9.2", 1),
        ];
        let engine = engine_for(true);
        let out = dir.join("folder");
        let (run, entries, _) = run_job(&engine, &items, &out, false);
        assert!(entries.is_empty());
        assert_eq!(run.instances_written, 4, "{:?}", run.failures);
        assert_eq!(run.saved_dicom, Some(Ok("in 2 studies".to_owned())));

        let refs = |obj: &InMemDicomObject, tag: Tag| -> Vec<(String, String)> {
            let mut refs: Vec<(String, String)> = obj
                .element(tag)
                .map(|e| {
                    e.items()
                        .unwrap()
                        .iter()
                        .map(|i| (text_of(i, 0x0008, 0x1150), text_of(i, 0x0008, 0x1155)))
                        .collect()
                })
                .unwrap_or_default();
            refs.sort();
            refs
        };
        let docs = doc_files(&out);
        assert_eq!(docs.len(), 2);
        let mut instance_refs = 0;
        for doc in &docs {
            let report = dicom_object::open_file(doc).unwrap();
            let study = text_of(&report, 0x0020, 0x000D);
            assert!(!study.starts_with("1.2.826.0.9."), "the remapped UID");
            assert_eq!(text_of(&report, 0x0028, 0x0302), "NO");
            // What was written into the same study folder, by kind.
            let (mut images, mut others) = (Vec::new(), Vec::new());
            let study_dir = doc.parent().unwrap().parent().unwrap();
            for series in std::fs::read_dir(study_dir).unwrap().flatten() {
                if series.path() == doc.parent().unwrap() {
                    continue;
                }
                for file in std::fs::read_dir(series.path()).unwrap().flatten() {
                    let o = dicom_object::open_file(file.path()).unwrap();
                    assert_eq!(text_of(&o, 0x0020, 0x000D), study);
                    assert_eq!(
                        text_of(&o, 0x0010, 0x0020),
                        text_of(&report, 0x0010, 0x0020)
                    );
                    let r = (text_of(&o, 0x0008, 0x0016), text_of(&o, 0x0008, 0x0018));
                    if text_of(&o, 0x0008, 0x0060) == "CT" {
                        images.push(r);
                    } else {
                        others.push(r);
                    }
                }
            }
            images.sort();
            others.sort();
            assert!(!images.is_empty());
            assert_eq!(refs(&report, tags::REFERENCED_IMAGE_SEQUENCE), images);
            assert_eq!(refs(&report, tags::REFERENCED_INSTANCE_SEQUENCE), others);
            if others.is_empty() {
                assert!(report.element(tags::REFERENCED_INSTANCE_SEQUENCE).is_err());
            }
            instance_refs += others.len();
        }
        assert_eq!(instance_refs, 1, "the RT Structure Set, once");

        let staged = dir.join("stage");
        let (_, entries, _) = run_job(&engine, &items, &staged, true);
        let docs = doc_files(&staged);
        assert_eq!(entries.len(), 2);
        for doc in docs {
            assert!(entries.iter().any(|e| e.source == doc));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A study none of whose instances was written gets no report instance.
    #[test]
    fn failed_study_gets_no_report_instance() {
        let (dir, _) = temp();
        let (src, out) = (dir.join("src"), dir.join("out"));
        std::fs::create_dir_all(&src).unwrap();
        let mut gone = ct_item(&src, "1.2.826.0.9.2", 1);
        gone.path = src.join("missing.dcm");
        let items = vec![ct_item(&src, "1.2.826.0.9.1", 1), gone];
        let (run, _, _) = run_job(&engine_for(true), &items, &out, false);
        assert_eq!(run.instances_failed, 1);
        assert_eq!(doc_files(&out).len(), 1);
        assert_eq!(run.saved_dicom, Some(Ok("in 1 study".to_owned())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_strict_run_writes_no_report_instance() {
        let (dir, _) = temp();
        let (src, out) = (dir.join("src"), dir.join("out"));
        std::fs::create_dir_all(&src).unwrap();
        let items = vec![ct_item(&src, "1.2.826.0.9.1", 1)];
        let (run, _, report) = run_job(&engine_for(false), &items, &out, false);
        assert!(report.is_none());
        assert_eq!(run.instances_written, 1, "{:?}", run.failures);
        assert!(doc_files(&out).is_empty());
        assert_eq!(run.saved_dicom, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The de-identified folder tree is named after the written UIDs, never
    /// the originals: an original UID leads back to the source.
    #[test]
    fn output_folders_carry_no_original_uid() {
        let (dir, _) = temp();
        let (src, out) = (dir.join("src"), dir.join("out"));
        std::fs::create_dir_all(&src).unwrap();
        let items = vec![ct_item(&src, "1.2.826.0.9.1", 1)];
        run_job(&engine_for(true), &items, &out, false);
        let mut stack = vec![out.clone()];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).unwrap().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                assert!(!name.contains("1.2.826.0.9"), "{name}");
                if entry.path().is_dir() {
                    stack.push(entry.path());
                }
            }
        }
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
            DataElement::new(tags::SOP_INSTANCE_UID, VR::UI, sop),
            DataElement::new(tags::PATIENT_NAME, VR::PN, name),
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
        obj.element(tags::PATIENT_NAME)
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
