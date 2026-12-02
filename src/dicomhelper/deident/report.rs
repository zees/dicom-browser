//! What one instance's de-identification or modification changed.
//!
//! **A de-identification report never records values.** It carries tags,
//! actions and value *lengths* only. A report that quoted the original values
//! would be a PHI leak the moment it was exported or shown in a log, which
//! defeats the tool.
//!
//! A *modification* report (plan-56) does record `before → after` values,
//! because there the values are the point: the user renamed a patient and
//! wants to see that the rename happened. The engine fills them only in
//! Modify mode.

use std::collections::{BTreeMap, HashMap, HashSet};

use dicom_core::Tag;

use super::config::JobMode;
use super::profile::Action;

/// Longest value quoted in a modification report.
const MAX_REPORT_VALUE_CHARS: usize = 64;
/// Distinct `before → after` examples kept per attribute row.
const MAX_REPORT_EXAMPLES: usize = 5;

/// One attribute the engine acted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeidChange {
    pub tag: Tag,
    /// Sequence nesting depth: 0 for a top-level attribute.
    pub depth: u8,
    pub action: Action,
    /// Value length in bytes before the action.
    pub before_len: usize,
    /// Value length in bytes afterwards; 0 for a removed attribute.
    pub after_len: usize,
    /// The values, in Modify mode only (see the module docs).
    pub values: Option<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeidReport {
    pub changes: Vec<DeidChange>,
    /// SOP Instance UID the object had on the way in, and the one it has now.
    /// The worker needs both to name the output file and to correlate progress
    /// with the instance it started from. The pair is linkage material, which
    /// is why [`RunReport`] aggregates and drops it: an exported report names
    /// an original UID only for an instance that failed.
    pub original_sop_uid: String,
    pub new_sop_uid: String,
    /// Patient's Name, Study and Series Instance UID as written, for the
    /// report's list of written instances.
    pub new_patient_name: String,
    pub new_study_uid: String,
    pub new_series_uid: String,
    /// Modality and SOP Class UID, for the same list.
    pub modality: String,
    pub sop_class_uid: String,
    /// Things a custom rule could not do and would not guess at — a missing
    /// intermediate sequence, an out-of-range item index, a value that does not
    /// fit the attribute's VR. Carries tags and reasons, never values.
    pub notes: Vec<String>,
    /// What the defacing stage did (plan-57 §7).
    pub deface: DefaceOutcome,
    /// Why the object must not be written, when the engine could not finish
    /// it cleanly — a sequence nested too deep to walk, or a check of the
    /// Strict preset that failed. The first reason wins. Carries no values.
    pub refused: Option<Refusal>,
}

/// Why the engine or a check of the Strict preset refused an object. The
/// report and the Anonymize tab tell these apart; [`Refusal::text`] is what
/// they show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalKind {
    /// Burned In Annotation is YES, or missing where burned-in text is common.
    BurnedIn,
    /// The replacement Patient ID contains the original one.
    PseudonymConflict,
    /// An encapsulated document, whose content nothing examines.
    EncapsulatedDocument,
    /// Strict without a defacing job.
    NoDefacingJob,
    /// The image may show the face and was not defaced.
    FaceNotDefaced,
    /// No Body Part Examined, not defaced, and not confirmed to show no face.
    FaceUnconfirmed,
    /// Sequences nested deeper than the engine walks.
    TooDeep,
}

/// A refusal: what kind, and the sentence that states it. The sentence names
/// what failed, never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub kind: RefusalKind,
    pub text: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// Why the defacing stage refused an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaceFailureKind {
    /// The object's frame of reference is not covered by the defacing job.
    NotCovered,
    /// Anything else: an object it cannot mask, pixel data it cannot read, …
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaceFailure {
    pub kind: DefaceFailureKind,
    pub text: String,
}

impl DefaceFailure {
    pub fn other(text: impl Into<String>) -> Self {
        Self {
            kind: DefaceFailureKind::Other,
            text: text.into(),
        }
    }
}

impl std::fmt::Display for DefaceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// Why an instance of a run was not written. Displays as the worker logs and
/// the tab lists it; [`failure_reason`] is what the report may carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotWritten {
    /// The engine or a Strict check refused it.
    Refused(Refusal),
    /// The defacing stage refused it.
    Defacing(DefaceFailure),
    /// The retrieved copy could not be opened; the detail names the file.
    Unreadable(String),
    /// Writing the result failed; the detail names the file.
    Unwritable(String),
}

impl std::fmt::Display for NotWritten {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(r) => write!(f, "{REFUSED_PREFIX}{r}"),
            Self::Defacing(d) => write!(f, "{DEFACE_PREFIX}{d}"),
            Self::Unreadable(detail) | Self::Unwritable(detail) => f.write_str(detail),
        }
    }
}

impl std::error::Error for NotWritten {}

/// What pipeline step 7a did to one object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DefaceOutcome {
    /// No defacing job, or an object it does not touch (RTDOSE, RTPLAN, …).
    #[default]
    NotApplicable,
    /// An image, with the number of pixels removed (0 is a valid answer: the
    /// image was checked and had nothing to remove).
    Masked { pixels: usize },
    /// An RTSTRUCT: contour items cut, and items removed outright.
    Clipped {
        contours_cut: usize,
        contours_removed: usize,
    },
    /// A SEG: frames that lost voxels, and the voxels cleared.
    SegClipped { frames: usize, voxels: usize },
    /// Written as it was, by the operator's choice; the reason says why.
    WrittenUnmasked(String),
    /// Not written.
    Failed(DefaceFailure),
}

// ---------------------------------------------------------------------------
// Run report
// ---------------------------------------------------------------------------

/// One `(tag, action)` pair across the whole job.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttributeSummary {
    /// Instances in which this tag was acted on this way.
    pub instances: usize,
    /// Times in total — a tag inside a sequence is acted on once per item, so
    /// this exceeds `instances` for nested attributes.
    pub occurrences: usize,
    /// Deepest sequence nesting it was found at; 0 = top level only.
    pub max_depth: u8,
    /// Up to [`MAX_REPORT_EXAMPLES`] distinct `before → after` pairs with how
    /// often each occurred. Modify mode only; empty otherwise.
    pub examples: Vec<((String, String), usize)>,
    /// More distinct pairs than were kept.
    pub more_examples: bool,
}

/// One written instance in [`WrittenTree`].
#[derive(Debug, Clone, Default)]
struct WrittenInstance {
    sop_uid: String,
    modality: String,
    sop_class_uid: String,
}

type WrittenTree = BTreeMap<String, BTreeMap<String, BTreeMap<String, Vec<WrittenInstance>>>>;

/// What a whole job did, aggregated.
///
/// Per-instance detail is deliberately **not** kept: 500 CT slices produce 500
/// near-identical rows per tag, and the useful statement is "PatientName was
/// removed from 500 objects", not the same line 500 times. Aggregating also
/// keeps the report from becoming a UID map — the de-identification report
/// names no original UID, since a Strict run's travels with the output. It
/// does list the written instances as the output identifies them (patient
/// name, study, series, SOP Instance UIDs), which the output says anyway.
/// Which instances failed is the tab's to show, where the operator can still
/// act on it.
#[derive(Debug, Clone, Default)]
pub struct RunReport {
    /// Modify or de-identify: decides the title and whether values appear.
    pub mode: JobMode,
    /// Local time the job started, `YYYY-MM-DD HH:MM:SS`.
    pub started: String,
    /// The preset or saved profile the settings came from.
    pub profile: String,
    /// Where the output went, as shown in the tab.
    pub destination: String,
    /// The PS3.15 option codes the written objects claim in
    /// DeidentificationMethodCodeSequence — the report's strongest line, since
    /// it is what the data itself says about how it was handled.
    pub method_codes: Vec<(String, String)>,
    pub instances_written: usize,
    pub instances_failed: usize,
    /// Keyed by tag and action label.
    attributes: HashMap<(Tag, &'static str), AttributeSummary>,
    /// Engine notes, deduplicated with the number of instances that hit them.
    notes: HashMap<String, usize>,
    /// The written instances by their new identity: Patient's Name → Study
    /// Instance UID → Series Instance UID → SOP Instance UIDs, in the order
    /// they were written.
    written: WrittenTree,
    /// `(original SOP Instance UID, error)` for the instances that failed.
    /// The de-identification report states only [`failure_reason`]s.
    pub failures: Vec<(String, NotWritten)>,
    /// The defacing section, when the job defaced (plan-57 §7).
    pub deface: Option<DefaceSummary>,
    /// Who ran a Strict job, where and when — set only for the locked preset,
    /// whose report is saved as evidence.
    pub audit: Option<RunAudit>,
    /// Where a Strict run put its PDF report — a path, or a file name in the
    /// zip — or why it could not. Not part of the report itself.
    pub saved_pdf: Option<Result<String, String>>,
    /// Where a Strict run stored its report as Encapsulated PDF instances, one
    /// per study (plan-64), or why it could not. Not part of the report itself.
    pub saved_dicom: Option<Result<String, String>>,
}

/// The accountability lines of a Strict run's report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunAudit {
    /// The logged-in operating-system user, `DOMAIN\user` where there is one.
    pub operator: String,
    /// The workstation's host name.
    pub workstation: String,
    /// Local time the job finished, with its UTC offset.
    pub finished: String,
}

/// One frame of reference of a defacing job, as the report states it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DefaceFrameRow {
    /// Its position in the job, from 1 — never the UID.
    pub number: String,
    /// *Authored* / *Registered via …* / *Write unmasked*.
    pub coverage: String,
    /// Plane, block and fill in that frame's patient mm; empty when unmasked.
    pub geometry: Vec<String>,
}

/// The defacing part of a run, aggregated (plan-57 §7).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DefaceSummary {
    pub frames: Vec<DefaceFrameRow>,
    /// The codes a defaced object claims; the rest claim
    /// [`RunReport::method_codes`].
    pub codes: Vec<(String, String)>,
    pub images_masked: usize,
    pub pixels_masked: usize,
    pub rtstruct_clipped: usize,
    pub contours_cut: usize,
    pub contours_removed: usize,
    pub seg_clipped: usize,
    pub seg_frames: usize,
    pub seg_voxels: usize,
    /// Objects written unmasked, by reason.
    pub unmasked: std::collections::BTreeMap<String, usize>,
    /// Objects the defacing stage refused (also listed under Failures).
    pub failed: usize,
    /// Frames of reference with a cut plane or block, authored or carried.
    pub frames_defaced: usize,
    /// Frames the operator confirmed in a viewer to show no face.
    pub frames_confirmed_no_face: usize,
    /// Frames whose Body Part Examined names a region without the face.
    pub frames_no_face: usize,
}

impl DefaceSummary {
    /// The report's frame rows for `job`, with the codes defaced objects claim.
    pub fn new(job: &crate::model::deface::DefaceJob, codes: Vec<(String, String)>) -> Self {
        use crate::model::deface::ForCoverage;
        let v = |p: [f64; 3]| format!("({:.1}, {:.1}, {:.1})", p[0], p[1], p[2]);
        let d = |p: [f64; 3]| format!("({:.3}, {:.3}, {:.3})", p[0], p[1], p[2]);
        // Frames are numbered, not named: the report travels with the output,
        // and an original UID — even a shortened one — leads back to the source.
        let number = |uid: &str| {
            job.coverage
                .keys()
                .position(|k| k == uid)
                .map(|i| (i + 1).to_string())
                .unwrap_or_else(|| "outside this job".to_owned())
        };
        let frames = job
            .coverage
            .iter()
            .map(|(uid, coverage)| {
                let kind = match coverage {
                    ForCoverage::Authored(_) => "Authored".to_owned(),
                    ForCoverage::Registered {
                        from_for, via_regs, ..
                    } => format!(
                        "Registered from frame {} via {} rigid REG(s)",
                        number(from_for),
                        via_regs.len()
                    ),
                    ForCoverage::WriteUnmasked => "Write unmasked".to_owned(),
                    ForCoverage::NoFace { confirmed: false } => {
                        "No face — Body Part Examined".to_owned()
                    }
                    ForCoverage::NoFace { confirmed: true } => {
                        "No face — confirmed by the operator".to_owned()
                    }
                };
                let mut geometry = Vec::new();
                if let Some(spec) = coverage.spec() {
                    if let Some(p) = &spec.plane {
                        geometry.push(format!(
                            "cut plane: point {} mm, normal {}",
                            v(p.point),
                            d(p.normal)
                        ));
                    }
                    if let Some(b) = &spec.block {
                        geometry.push(format!(
                            "dental block: centre {} mm, axes {} {} {}, size {:.1} × {:.1} × {:.1} mm",
                            v(b.center),
                            d(b.axes[0]),
                            d(b.axes[1]),
                            d(b.axes[2]),
                            2.0 * b.half[0],
                            2.0 * b.half[1],
                            2.0 * b.half[2]
                        ));
                    }
                    geometry.push(format!("fill: {}", spec.fill.label()));
                }
                DefaceFrameRow {
                    number: number(uid),
                    coverage: kind,
                    geometry,
                }
            })
            .collect();
        let count = |f: fn(&ForCoverage) -> bool| job.coverage.values().filter(|c| f(c)).count();
        Self {
            frames,
            codes,
            frames_defaced: count(|c| c.spec().is_some()),
            frames_confirmed_no_face: count(|c| {
                matches!(c, ForCoverage::NoFace { confirmed: true })
            }),
            frames_no_face: count(|c| matches!(c, ForCoverage::NoFace { confirmed: false })),
            ..Default::default()
        }
    }

    /// The *Defacing* section. The codes defaced objects claim are listed with
    /// the run's other options, not here.
    pub fn to_markdown(&self) -> String {
        let mut out = String::from("\n## Defacing\n\n");
        out.push_str(
            "Operator-positioned cut plane and dental block, applied to every image \
             with plane geometry in each frame of reference below, and to the \
             RTSTRUCT contours and SEG frames in it. Frames of reference are \
             numbered; their UIDs are not stated.\n\n",
        );
        out.push_str("| Frame of reference | Coverage | Geometry (patient mm) |\n");
        out.push_str("|---:|---|---|\n");
        for row in &self.frames {
            let geometry = if row.geometry.is_empty() {
                "—".to_owned()
            } else {
                row.geometry.join("<br>")
            };
            out.push_str(&format!(
                "| {} | {} | {} |\n",
                row.number, row.coverage, geometry
            ));
        }

        out.push_str("\n| Objects | Count |\n|---|---:|\n");
        out.push_str(&format!(
            "| Images masked | {} ({} pixels) |\n",
            self.images_masked, self.pixels_masked
        ));
        out.push_str(&format!(
            "| RTSTRUCT clipped | {} ({} contours cut, {} removed) |\n",
            self.rtstruct_clipped, self.contours_cut, self.contours_removed
        ));
        out.push_str(&format!(
            "| SEG clipped | {} ({} frames touched, {} voxels) |\n",
            self.seg_clipped, self.seg_frames, self.seg_voxels
        ));
        for (reason, count) in &self.unmasked {
            out.push_str(&format!("| Written unmasked — {reason} | {count} |\n"));
        }
        out.push_str(&format!("| Refused by defacing | {} |\n", self.failed));

        out.push_str(
            "\nWhether the face is gone is the operator's judgement of the 3-D \
             preview; ears and other features are not covered.\n",
        );
        out
    }

    fn add(&mut self, outcome: &DefaceOutcome) {
        match outcome {
            DefaceOutcome::NotApplicable => {}
            DefaceOutcome::Masked { pixels } => {
                self.images_masked += 1;
                self.pixels_masked += pixels;
            }
            DefaceOutcome::Clipped {
                contours_cut,
                contours_removed,
            } => {
                self.rtstruct_clipped += 1;
                self.contours_cut += contours_cut;
                self.contours_removed += contours_removed;
            }
            DefaceOutcome::SegClipped { frames, voxels } => {
                self.seg_clipped += 1;
                self.seg_frames += frames;
                self.seg_voxels += voxels;
            }
            DefaceOutcome::WrittenUnmasked(reason) => {
                *self.unmasked.entry(reason.clone()).or_default() += 1;
            }
            DefaceOutcome::Failed(_) => self.failed += 1,
        }
    }
}

impl RunReport {
    /// Start a report for a job. `destination` is filled in at the end, when
    /// the zip (if any) has actually been written.
    pub fn new(started: String, profile: String, method_codes: Vec<(String, String)>) -> Self {
        Self {
            started,
            profile,
            method_codes,
            ..Default::default()
        }
    }

    /// Fold one instance's report in.
    pub fn add(&mut self, report: &DeidReport) {
        self.instances_written += 1;
        let mut seen: HashSet<(Tag, &'static str)> = HashSet::new();
        for change in &report.changes {
            let key = (change.tag, change.action.label());
            let entry = self.attributes.entry(key).or_default();
            entry.occurrences += 1;
            entry.max_depth = entry.max_depth.max(change.depth);
            if seen.insert(key) {
                entry.instances += 1;
            }
            if let Some((before, after)) = &change.values {
                let pair = (short(before), short(after));
                if let Some((_, count)) = entry.examples.iter_mut().find(|(p, _)| *p == pair) {
                    *count += 1;
                } else if entry.examples.len() < MAX_REPORT_EXAMPLES {
                    entry.examples.push((pair, 1));
                } else {
                    entry.more_examples = true;
                }
            }
        }
        for note in &report.notes {
            *self.notes.entry(note.clone()).or_default() += 1;
        }
        if let Some(deface) = &mut self.deface {
            deface.add(&report.deface);
        }
        if !report.new_sop_uid.is_empty() {
            self.written
                .entry(report.new_patient_name.clone())
                .or_default()
                .entry(report.new_study_uid.clone())
                .or_default()
                .entry(report.new_series_uid.clone())
                .or_default()
                .push(WrittenInstance {
                    sop_uid: report.new_sop_uid.clone(),
                    modality: report.modality.clone(),
                    sop_class_uid: report.sop_class_uid.clone(),
                });
        }
    }

    /// The written instances as a nested Markdown list, one level per
    /// Patient's Name, study, series and instance.
    fn written_section(&self) -> String {
        fn or_none(value: &str) -> String {
            if value.is_empty() {
                "(none)".to_owned()
            } else {
                md_cell(value)
            }
        }
        let mut out = String::from("\n## De-identified instances\n\n");
        out.push_str(
            "The written objects as the output identifies them: Patient's Name, Study \
             Instance UID, Series Instance UID and SOP Instance UIDs, each with its \
             Modality and SOP Class.\n\n",
        );
        for (patient, studies) in &self.written {
            out.push_str(&format!("- Patient: {}\n", or_none(patient)));
            for (study, series) in studies {
                out.push_str(&format!("  - Study: {}\n", or_none(study)));
                for (series_uid, sops) in series {
                    out.push_str(&format!(
                        "    - Series: {} ({} instance(s))\n",
                        or_none(series_uid),
                        sops.len()
                    ));
                    for sop in sops {
                        out.push_str(&format!(
                            "      - {} — {}, {}\n",
                            md_cell(&sop.sop_uid),
                            or_none(&sop.modality),
                            or_none(&sop_class_name(&sop.sop_class_uid))
                        ));
                    }
                }
            }
        }
        out
    }

    pub fn add_failure(&mut self, sop_uid: String, error: NotWritten) {
        self.instances_failed += 1;
        self.failures.push((sop_uid, error));
    }

    /// The destination as the de-identification report states it: the folder
    /// or archive name without its path, which may name the patient or the
    /// operator's folders. The tab keeps showing the full path.
    fn destination_name(&self) -> String {
        std::path::Path::new(&self.destination)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.destination.clone())
    }

    /// Why instances were not written, as [`failure_reason`] states it, most
    /// frequent first.
    pub fn failure_reasons(&self) -> Vec<(String, usize)> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for (_, error) in &self.failures {
            *counts.entry(failure_reason(error)).or_default() += 1;
        }
        let mut rows: Vec<(String, usize)> = counts.into_iter().collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        rows
    }

    /// Attribute rows, most-affected first, then by tag so the order is stable.
    pub fn rows(&self) -> Vec<(Tag, &'static str, &AttributeSummary)> {
        let mut rows: Vec<_> = self
            .attributes
            .iter()
            .map(|((tag, action), summary)| (*tag, *action, summary))
            .collect();
        rows.sort_by(|a, b| {
            b.2.instances
                .cmp(&a.2.instances)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(b.1))
        });
        rows
    }

    /// Notes, most frequent first.
    pub fn note_rows(&self) -> Vec<(&str, usize)> {
        let mut rows: Vec<(&str, usize)> = self
            .notes
            .iter()
            .map(|(text, count)| (text.as_str(), *count))
            .collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        rows
    }

    /// Total attribute actions across the job.
    pub fn total_changes(&self) -> usize {
        self.attributes.values().map(|s| s.occurrences).sum()
    }

    /// The report as Markdown, which is what gets saved.
    ///
    /// Markdown rather than CSV because the audience is a person — a data
    /// controller, an ethics board, or the operator checking that a rule fired.
    /// The attribute table is still a plain pipe table, so a spreadsheet import
    /// is a paste away.
    pub fn to_markdown(&self) -> String {
        self.markdown(true)
    }

    /// [`Self::to_markdown`], with or without the Destination line. The copy
    /// embedded in the data leaves it out: the operator chose the name, which
    /// may well name the patient (`Mueller_anon.zip`), and inside the data set
    /// the destination is self-evident (plan-64 decision 6).
    fn markdown(&self, with_destination: bool) -> String {
        if self.mode == JobMode::Modify {
            return self.to_markdown_modify();
        }
        let mut out = String::new();
        out.push_str("# De-identification run report\n\n");
        match &self.audit {
            Some(audit) => {
                out.push_str(&format!("- **Started:** {}\n", self.started));
                out.push_str(&format!("- **Finished:** {}\n", audit.finished));
                out.push_str(&format!("- **Operator:** {}\n", audit.operator));
                out.push_str(&format!("- **Workstation:** {}\n", audit.workstation));
            }
            None => out.push_str(&format!("- **Run:** {}\n", self.started)),
        }
        out.push_str(&software_line());
        out.push_str(&format!("- **Profile:** {}\n", self.profile));
        if with_destination {
            out.push_str(&format!("- **Destination:** {}\n", self.destination_name()));
        }
        out.push_str(&format!(
            "- **Instances:** {} written, {} failed\n",
            self.instances_written, self.instances_failed
        ));
        out.push_str(&format!(
            "- **Attribute actions:** {}\n",
            self.total_changes()
        ));

        out.push_str("\n## Options claimed by the written objects\n\n");
        if self.method_codes.is_empty() {
            out.push_str(
                "**None.** These settings do not implement the PS3.15 Basic Application \
                 Level Confidentiality Profile, so the objects carry no \
                 DeidentificationMethodCodeSequence (0012,0064) and are stamped \
                 PatientIdentityRemoved (0012,0062) = `NO`. What was done is in \
                 DeidentificationMethod (0012,0063).\n",
            );
        } else {
            out.push_str(
                "DeidentificationMethodCodeSequence (0012,0064), coding scheme `DCM`:\n\n",
            );
            for (value, meaning) in &self.method_codes {
                out.push_str(&format!("- `{value}` {meaning}: claimed by all objects\n"));
            }
            // What only a defaced object adds (113102).
            let defaced_only = self
                .deface
                .iter()
                .flat_map(|d| &d.codes)
                .filter(|code| !self.method_codes.iter().any(|(value, _)| *value == code.0));
            for (value, meaning) in defaced_only {
                out.push_str(&format!(
                    "- `{value}` {meaning}: claimed by defaced objects\n"
                ));
            }
        }

        if let Some(deface) = &self.deface {
            out.push_str(&deface.to_markdown());
        }

        out.push_str("\n## Attributes\n\n");
        out.push_str("| Tag | Keyword | Action | Instances | Occurrences | Max depth |\n");
        out.push_str("|---|---|---|---:|---:|---:|\n");
        for (tag, action, summary) in self.rows() {
            let key = format!("({:04X},{:04X})", tag.group(), tag.element());
            let keyword = crate::dicom_attribute_lookup::global_lookup()
                .entries
                .get(&key)
                .map(|(name, _vr)| name.clone())
                .unwrap_or_else(|| "(private or unknown)".to_owned());
            out.push_str(&format!(
                "| {key} | {keyword} | {action} | {} | {} | {} |\n",
                summary.instances, summary.occurrences, summary.max_depth
            ));
        }

        let notes = self.note_rows();
        if !notes.is_empty() {
            out.push_str("\n## Notes\n\n");
            out.push_str(
                "Things the engine would not guess at — an unresolved rule path, a value \
                 that did not fit its VR, a date it could not parse.\n\n",
            );
            for (text, count) in notes {
                out.push_str(&format!("- ({count}×) {text}\n"));
            }
        }

        if !self.failures.is_empty() {
            out.push_str("\n## Not included\n\n");
            out.push_str(&format!(
                "{} instance(s) were **not** written, for the reasons below. The \
                 report does not name them: it travels with the output, and an \
                 original UID leads back to the source. The application listed \
                 them when the run finished.\n\n",
                self.failures.len()
            ));
            out.push_str("| Reason | Instances |\n|---|---:|\n");
            for (reason, count) in self.failure_reasons() {
                out.push_str(&format!("| {reason} | {count} |\n"));
            }
        }

        if let Some(audit) = &self.audit {
            out.push_str(&self.regulatory_section(audit));
        }

        if !self.written.is_empty() {
            out.push_str(&self.written_section());
        }

        out.push_str(
            "\n---\n\nThis report records tags, actions and counts, and names the \
             written objects as the output identifies them — it quotes no other \
             attribute value. It is evidence of what was done, not a copy of what was removed. ",
        );
        if self.audit.is_some() {
            out.push_str(
                "Pixel data is not cleaned of burned-in text. The Strict preset did not \
                 write instances that declare burned-in annotation, nor those of \
                 ultrasound, secondary capture, photographic and projection images that \
                 do not declare it either way; burned-in text in any other image would \
                 survive.\n",
            );
        } else {
            out.push_str(
                "Pixel data is not examined for burned-in text: burned-in identity, if \
                 any, survives.\n",
            );
        }
        out
    }

    /// Failed instances `is` accepts.
    fn failures_where(&self, is: impl Fn(&NotWritten) -> bool) -> usize {
        self.failures.iter().filter(|(_, e)| is(e)).count()
    }

    /// How the measures of a Strict run relate to HIPAA Safe Harbor and the
    /// GDPR, with this run's numbers. Informative: it documents what the
    /// software did and names what it cannot decide.
    fn regulatory_section(&self, audit: &RunAudit) -> String {
        let deface = self.deface.clone().unwrap_or_default();
        fn refused(e: &NotWritten, kinds: &[RefusalKind]) -> bool {
            matches!(e, NotWritten::Refused(r) if kinds.contains(&r.kind))
        }
        let burned_in = self.failures_where(|e| refused(e, &[RefusalKind::BurnedIn]));
        let not_defaced = self.failures_where(|e| {
            matches!(e, NotWritten::Defacing(_))
                || refused(
                    e,
                    &[RefusalKind::FaceNotDefaced, RefusalKind::FaceUnconfirmed],
                )
        });
        let pseudonym = self.failures_where(|e| refused(e, &[RefusalKind::PseudonymConflict]));
        let documents = self.failures_where(|e| refused(e, &[RefusalKind::EncapsulatedDocument]));
        let refused = self.failures.len();

        let mut out = String::from("\n## Regulatory reference (informative)\n\n");
        out.push_str(
            "How the measures of this Strict run relate to the HIPAA Privacy Rule and the \
             GDPR. This section documents the technical measures applied; it does not \
             certify compliance. Whether the output is de-identified (HIPAA) or \
             anonymous (GDPR) is decided by the covered entity or the controller, who \
             must review what remains (last column).\n",
        );

        out.push_str("\n### HIPAA Safe Harbor, 45 CFR § 164.514(b)(2)\n\n");
        out.push_str("| Identifier | Measure applied in this run | Remains for review |\n");
        out.push_str("|---|---|---|\n");
        let rows: Vec<(String, String, &str)> = vec![
            (
                "(A) Names".into(),
                "Patient's Name replaced; names listed in PS3.15 Table E.1-1 emptied or \
                 removed; names the table does not list emptied"
                    .into(),
                "Names in other short text attributes; burned-in text",
            ),
            (
                "(B) Geographic subdivisions smaller than a state".into(),
                "Patient's Address, Region and Country of Residence removed".into(),
                "Free text",
            ),
            (
                "(C) Dates (except year); ages over 89".into(),
                "All dates removed or set to 19000101, the year included; birth date \
                 and age removed"
                    .into(),
                "—",
            ),
            (
                "(D) Telephone, (E) fax numbers, (F) e-mail addresses".into(),
                "Patient's Telephone Numbers and Telecom Information removed".into(),
                "Free text",
            ),
            (
                "(G) Social security, (H) medical record, (I) health plan, (J) account \
                 numbers"
                    .into(),
                format!(
                    "Patient ID replaced and checked not to contain the original \
                     ({pseudonym} instance(s) refused); Other Patient IDs, Accession \
                     Number, Admission ID, Issuer of Patient ID and insurance plan \
                     removed or emptied"
                ),
                "Free text",
            ),
            (
                "(K) Certificate or license numbers, (L) vehicle identifiers".into(),
                "Not DICOM attributes; all private attributes removed".into(),
                "Free text",
            ),
            (
                "(M) Device identifiers and serial numbers".into(),
                "Device Serial Number, Station Name and Device UID replaced".into(),
                "—",
            ),
            (
                "(N) URLs".into(),
                "URL attributes replaced or removed, including those the table does \
                 not list"
                    .into(),
                "—",
            ),
            (
                "(O) IP addresses".into(),
                "Not DICOM attributes; all private attributes removed".into(),
                "Free text",
            ),
            (
                "(P) Biometric identifiers".into(),
                "The face: see (Q)".into(),
                "—",
            ),
            (
                "(Q) Full-face photographs and comparable images".into(),
                format!(
                    "Defacing required for head and neck images. This run: {} frame(s) \
                     of reference defaced ({} image(s) masked, {} RT Structure Set(s) \
                     and {} Segmentation(s) clipped); {} confirmed in the viewer by the \
                     operator to show no face; {} without a face by Body Part \
                     Examined; {not_defaced} instance(s) not written because they were \
                     not defaced",
                    deface.frames_defaced,
                    deface.images_masked,
                    deface.rtstruct_clipped,
                    deface.seg_clipped,
                    deface.frames_confirmed_no_face,
                    deface.frames_no_face,
                ),
                "Ears and other features; the operator's judgement of the 3-D preview \
                 and of each confirmation",
            ),
            (
                "(R) Any other unique identifying number, characteristic or code".into(),
                "All UIDs replaced from a random seed that is not stored, so no \
                 re-identification code is retained (§ 164.514(c)); private attributes \
                 removed; this report names no original UID"
                    .into(),
                "—",
            ),
            (
                "Burned-in text (any identifier)".into(),
                format!(
                    "Not written: instances declaring burned-in annotation, and \
                     ultrasound, secondary capture, photographic and projection images \
                     not declaring it ({burned_in} instance(s))"
                ),
                "Burned-in text in other images, e.g. CT or MR",
            ),
            (
                "Encapsulated documents (any identifier)".into(),
                format!(
                    "Not written: the content of a PDF, CDA or other encapsulated \
                     document is not examined ({documents} instance(s))"
                ),
                "—",
            ),
            (
                "(b)(2)(ii) No actual knowledge of re-identifiability".into(),
                "Cannot be established by software".into(),
                "The covered entity",
            ),
        ];
        for (identifier, measure, remains) in rows {
            out.push_str(&format!("| {identifier} | {measure} | {remains} |\n"));
        }

        out.push_str("\n### GDPR (EU 2016/679) and BDSG\n\n");
        out.push_str("| Reference | Relevance to this run |\n|---|---|\n");
        let gdpr: Vec<(&str, String)> = vec![
            (
                "Art. 4(5), Recital 26 — pseudonymisation, anonymous information",
                "Identity and UIDs replaced; the UID seed is not stored. Image content \
                 (anatomy, implants, rare findings) may still allow identification; \
                 whether the output is pseudonymised or anonymous is the controller's \
                 decision."
                    .into(),
            ),
            (
                "Art. 5(1)(c) — data minimisation",
                "PS3.15 Basic Application Level Confidentiality Profile without retain \
                 options; all private attributes removed."
                    .into(),
            ),
            (
                "Art. 5(2), Art. 30 — accountability, records of processing",
                format!(
                    "This report: operator {}, workstation {}, run from {} to {}.",
                    audit.operator, audit.workstation, self.started, audit.finished
                ),
            ),
            (
                "Art. 9 — health data",
                "Unchanged by this run: if the output is personal data, it remains \
                 health data."
                    .into(),
            ),
            (
                "Art. 25 — data protection by design and by default",
                format!(
                    "Locked preset; instances that could not be cleaned are not written \
                     ({refused} instance(s))."
                ),
            ),
            (
                "Art. 32(1)(a) — security of processing",
                "Pseudonymisation, one of the security measures the article names. \
                 The output is not encrypted: protect it in transit and at rest."
                    .into(),
            ),
            (
                "Art. 89(1) — safeguards for research",
                "Pseudonymisation, which the article names as a safeguard for research. \
                 Other safeguards (ethics approval, contracts, access control) are the \
                 controller's."
                    .into(),
            ),
            (
                "§ 22(2), § 27 BDSG",
                "Pseudonymisation is one of the measures § 22(2) no. 6 requires for \
                 health data, on which § 27(1) makes research without consent depend. \
                 § 27(3) asks for anonymisation as soon as the research purpose allows, \
                 and for anything that links back to a person to be kept apart from the \
                 data: this report, which travels with the output, names no original \
                 UID, and the UID seed is not stored."
                    .into(),
            ),
        ];
        for (reference, relevance) in gdpr {
            out.push_str(&format!("| {reference} | {relevance} |\n"));
        }
        out
    }

    /// The report as a PDF, rendered from [`Self::to_markdown`].
    pub fn to_pdf(&self) -> Vec<u8> {
        self.pdf(true)
    }

    /// The PDF that goes into the report instances (plan-64): the same report
    /// without the Destination line.
    pub fn to_pdf_embedded(&self) -> Vec<u8> {
        self.pdf(false)
    }

    fn pdf(&self, with_destination: bool) -> Vec<u8> {
        let author = self
            .audit
            .as_ref()
            .map(|a| a.operator.as_str())
            .unwrap_or("");
        crate::markdown_pdf::markdown_to_pdf(
            &self.markdown(with_destination),
            &format!("De-identification run report — {}", self.started),
            author,
        )
    }

    /// The Modify-mode report: what changed, with values (plan-56 §1.4).
    fn to_markdown_modify(&self) -> String {
        let mut out = String::new();
        out.push_str("# Modification run report\n\n");
        out.push_str(&format!("- **Run:** {}\n", self.started));
        out.push_str(&software_line());
        out.push_str(&format!("- **Settings:** {}\n", self.profile));
        out.push_str(&format!("- **Destination:** {}\n", self.destination));
        out.push_str(&format!(
            "- **Instances:** {} written, {} failed\n",
            self.instances_written, self.instances_failed
        ));
        out.push_str(&format!(
            "- **Attribute actions:** {}\n",
            self.total_changes()
        ));

        out.push_str("\n## Attributes\n\n");
        out.push_str(
            "| Tag | Keyword | Action | Instances | Occurrences | Values (before → after) |\n",
        );
        out.push_str("|---|---|---|---:|---:|---|\n");
        for (tag, action, summary) in self.rows() {
            let key = format!("({:04X},{:04X})", tag.group(), tag.element());
            let keyword = crate::dicom_attribute_lookup::global_lookup()
                .entries
                .get(&key)
                .map(|(name, _vr)| name.clone())
                .unwrap_or_else(|| "(private or unknown)".to_owned());
            let mut values: Vec<String> = summary
                .examples
                .iter()
                .map(|((before, after), count)| {
                    let n = if *count > 1 {
                        format!(" ×{count}")
                    } else {
                        String::new()
                    };
                    format!("`{}` → `{}`{n}", md_cell(before), md_cell(after))
                })
                .collect();
            if summary.more_examples {
                values.push("…".to_owned());
            }
            out.push_str(&format!(
                "| {key} | {keyword} | {action} | {} | {} | {} |\n",
                summary.instances,
                summary.occurrences,
                values.join("<br>")
            ));
        }

        let notes = self.note_rows();
        if !notes.is_empty() {
            out.push_str("\n## Notes\n\n");
            for (text, count) in notes {
                out.push_str(&format!("- ({count}×) {text}\n"));
            }
        }
        if !self.failures.is_empty() {
            out.push_str("\n## Failures\n\n");
            for (sop_uid, error) in &self.failures {
                out.push_str(&format!("- `{sop_uid}` — {error}\n"));
            }
        }
        out.push_str(
            "\n---\n\nA modification run applies no confidentiality profile and claims \
             nothing about patient identity. Values are quoted as written, up to five \
             distinct examples per attribute.\n",
        );
        out
    }
}

/// How a [`NotWritten::Refused`] reads in the log and the tab. Formatting
/// only: nothing parses it back.
const REFUSED_PREFIX: &str = "not written: ";
/// How a [`NotWritten::Defacing`] reads, there and in the report's reasons.
const DEFACE_PREFIX: &str = "defacing: ";

/// Why an instance was not written, in words the report may carry into the
/// output: the refusal's reason without any UID, and no file path — an I/O
/// error names only what went wrong.
pub fn failure_reason(error: &NotWritten) -> String {
    match error {
        NotWritten::Refused(r) => redact_uids(&r.text),
        NotWritten::Defacing(d) => format!("{DEFACE_PREFIX}{}", redact_uids(&d.text)),
        NotWritten::Unreadable(_) => "the retrieved copy could not be read".to_owned(),
        NotWritten::Unwritable(_) => "the file could not be written".to_owned(),
    }
}

/// Replace every UID-like run in `text` — three or more dotted numbers, or a
/// shortened tail after `…` — with `(UID)`.
fn redact_uids(text: &str) -> String {
    // A run is digits and dots, optionally led by `…`.
    fn flush(out: &mut String, run: &mut String) {
        let tail = run.strip_prefix('…');
        let body = tail.unwrap_or(run);
        let has_digit = body.chars().any(|c| c.is_ascii_digit());
        if has_digit && (tail.is_some() || body.matches('.').count() >= 2) {
            out.push_str("(UID)");
            // A sentence's full stop is not part of the UID.
            if body.ends_with('.') {
                out.push('.');
            }
        } else {
            out.push_str(run);
        }
        run.clear();
    }
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() || c == '.' {
            run.push(c);
        } else {
            flush(&mut out, &mut run);
            if c == '…' {
                run.push(c);
            } else {
                out.push(c);
            }
        }
    }
    flush(&mut out, &mut run);
    out
}

/// The software that ran the job, as the written objects name it in their
/// Contributing Equipment Sequence.
fn software_line() -> String {
    format!(
        "- **Software:** {} {} ({})\n",
        super::EQUIPMENT_MODEL_NAME,
        env!("CARGO_PKG_VERSION"),
        super::EQUIPMENT_MANUFACTURER
    )
}

/// A value for the report: at most [`MAX_REPORT_VALUE_CHARS`] characters.
fn short(value: &str) -> String {
    let value = value.trim_end_matches(['\0', ' ']);
    if value.chars().count() > MAX_REPORT_VALUE_CHARS {
        format!(
            "{}…",
            value
                .chars()
                .take(MAX_REPORT_VALUE_CHARS)
                .collect::<String>()
        )
    } else {
        value.to_owned()
    }
}

/// A SOP Class UID by its standard name (`CT Image Storage`), or the UID
/// itself for a class the dictionary does not know.
fn sop_class_name(uid: &str) -> String {
    use dicom_core::dictionary::UidDictionary as _;
    dicom_dictionary_std::StandardSopClassDictionary
        .by_uid(uid)
        .map(|entry| entry.name.to_owned())
        .unwrap_or_else(|| uid.to_owned())
}

/// Keep a value from breaking the Markdown table.
fn md_cell(value: &str) -> String {
    value
        .replace('|', "\\|")
        .replace(['\n', '\r'], " ")
        .replace('`', "'")
}

impl DeidReport {
    pub fn record(
        &mut self,
        tag: Tag,
        depth: u8,
        action: Action,
        before_len: usize,
        after_len: usize,
    ) {
        self.changes.push(DeidChange {
            tag,
            depth,
            action,
            before_len,
            after_len,
            values: None,
        });
    }

    /// Record a change with its values. The engine calls this only in Modify
    /// mode; a de-identification never carries values.
    pub fn record_values(
        &mut self,
        tag: Tag,
        depth: u8,
        action: Action,
        before: String,
        after: String,
    ) {
        self.changes.push(DeidChange {
            tag,
            depth,
            action,
            before_len: before.len(),
            after_len: after.len(),
            values: Some((before, after)),
        });
    }

    pub fn note(&mut self, message: String) {
        log::debug!("de-identification: {message}");
        self.notes.push(message);
    }

    /// Refuse the object. A second reason does not replace the first.
    pub fn refuse(&mut self, kind: RefusalKind, why: impl Into<String>) {
        if self.refused.is_none() {
            self.refused = Some(Refusal {
                kind,
                text: why.into(),
            });
        }
    }

    /// How many attributes were acted on with `action`.
    pub fn count(&self, action: Action) -> usize {
        self.changes.iter().filter(|c| c.action == action).count()
    }

    /// Total attributes touched.
    pub fn len(&self) -> usize {
        self.changes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

/// One failure of every kind the anonymize worker records, with the text it
/// logged before the failures were typed — what `Display` must still give
/// (plan-77 phase 7 step 3 pinned the report and the tab's hints on these).
#[cfg(test)]
pub(crate) fn failure_fixture() -> Vec<(&'static str, NotWritten, &'static str)> {
    let refused = |kind, text: &str| {
        NotWritten::Refused(Refusal {
            kind,
            text: text.to_owned(),
        })
    };
    let defacing = |kind, text: &str| {
        NotWritten::Defacing(DefaceFailure {
            kind,
            text: text.to_owned(),
        })
    };
    use DefaceFailureKind::{NotCovered, Other};
    use RefusalKind::*;
    vec![
        (
            "1.2.10",
            refused(BurnedIn, "Burned In Annotation is YES"),
            "not written: Burned In Annotation is YES",
        ),
        (
            "1.2.11",
            refused(
                BurnedIn,
                "a US image without Burned In Annotation (0028,0301) may carry burned-in text",
            ),
            "not written: a US image without Burned In Annotation (0028,0301) may carry \
             burned-in text",
        ),
        (
            "1.2.12",
            refused(
                BurnedIn,
                "a secondary capture without Burned In Annotation (0028,0301) may carry \
                 burned-in text",
            ),
            "not written: a secondary capture without Burned In Annotation (0028,0301) may \
             carry burned-in text",
        ),
        (
            "1.2.13",
            refused(
                PseudonymConflict,
                "the replacement Patient ID contains the original Patient ID",
            ),
            "not written: the replacement Patient ID contains the original Patient ID",
        ),
        (
            "1.2.14",
            refused(
                EncapsulatedDocument,
                "an encapsulated document's content cannot be de-identified",
            ),
            "not written: an encapsulated document's content cannot be de-identified",
        ),
        (
            "1.2.15",
            refused(
                NoDefacingJob,
                "Strict requires a defacing job, and this run has none",
            ),
            "not written: Strict requires a defacing job, and this run has none",
        ),
        (
            "1.2.16",
            refused(
                FaceNotDefaced,
                "the image may show the face and was not defaced",
            ),
            "not written: the image may show the face and was not defaced",
        ),
        (
            "1.2.17",
            refused(
                FaceNotDefaced,
                "the image may show the face and was not defaced",
            ),
            "not written: the image may show the face and was not defaced",
        ),
        (
            "1.2.18",
            refused(
                FaceUnconfirmed,
                "the image has no Body Part Examined, was not defaced, and was not \
                 confirmed to show no face",
            ),
            "not written: the image has no Body Part Examined, was not defaced, and was not \
             confirmed to show no face",
        ),
        (
            "1.2.19",
            refused(
                TooDeep,
                "sequences are nested deeper than 32 levels; what lies below was not processed",
            ),
            "not written: sequences are nested deeper than 32 levels; what lies below was not \
             processed",
        ),
        (
            "1.2.20",
            defacing(
                NotCovered,
                "frame of reference …99.7 is not covered by the defacing job",
            ),
            "defacing: frame of reference …99.7 is not covered by the defacing job",
        ),
        (
            "1.2.21",
            defacing(
                NotCovered,
                "ROI 3: frame of reference …99.7 is not covered by the defacing job",
            ),
            "defacing: ROI 3: frame of reference …99.7 is not covered by the defacing job",
        ),
        (
            "1.2.22",
            defacing(Other, "enhanced multi-frame is not supported for defacing"),
            "defacing: enhanced multi-frame is not supported for defacing",
        ),
        (
            "1.2.23",
            defacing(
                Other,
                "cannot be masked (no pixel data); leave it out or write it unmasked",
            ),
            "defacing: cannot be masked (no pixel data); leave it out or write it unmasked",
        ),
        (
            "1.2.24",
            NotWritten::Unreadable("open /data/in/1.2.24.dcm: No such file or directory".into()),
            "open /data/in/1.2.24.dcm: No such file or directory",
        ),
        (
            "1.2.25",
            NotWritten::Unwritable("writing /data/out/x.dcm.part: No space left on device".into()),
            "writing /data/out/x.dcm.part: No space left on device",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(kind: RefusalKind, text: &str) -> NotWritten {
        NotWritten::Refused(Refusal {
            kind,
            text: text.to_owned(),
        })
    }

    fn defacing(kind: DefaceFailureKind, text: &str) -> NotWritten {
        NotWritten::Defacing(DefaceFailure {
            kind,
            text: text.to_owned(),
        })
    }
    use dicom_dictionary_std::tags;

    const PATIENT_NAME: Tag = tags::PATIENT_NAME;
    const REF_SOP_UID: Tag = tags::REFERENCED_SOP_INSTANCE_UID;

    fn instance(sop: &str, changes: &[(Tag, u8, Action)], notes: &[&str]) -> DeidReport {
        let mut report = DeidReport {
            original_sop_uid: sop.to_owned(),
            ..Default::default()
        };
        for (tag, depth, action) in changes {
            report.record(*tag, *depth, *action, 8, 0);
        }
        for note in notes {
            report.notes.push((*note).to_owned());
        }
        report
    }

    /// The point of aggregating: 500 slices that each lost PatientName are one
    /// row saying 500, not 500 rows.
    #[test]
    fn instances_are_counted_once_per_tag() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        for i in 0..3 {
            run.add(&instance(
                &format!("1.2.{i}"),
                &[(PATIENT_NAME, 0, Action::Zero)],
                &[],
            ));
        }
        let rows = run.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, PATIENT_NAME);
        assert_eq!(rows[0].2.instances, 3);
        assert_eq!(rows[0].2.occurrences, 3);
        assert_eq!(run.instances_written, 3);
    }

    /// A tag acted on several times inside one object counts once as an
    /// instance but many times as an occurrence — that difference is what tells
    /// the reader the attribute lives inside a sequence.
    #[test]
    fn occurrences_and_depth_track_sequences() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance(
            "1.2.3",
            &[
                (REF_SOP_UID, 1, Action::NewUid),
                (REF_SOP_UID, 2, Action::NewUid),
                (REF_SOP_UID, 1, Action::NewUid),
            ],
            &[],
        ));
        let rows = run.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].2.instances, 1);
        assert_eq!(rows[0].2.occurrences, 3);
        assert_eq!(rows[0].2.max_depth, 2);
    }

    /// The same tag under two different actions stays two rows: "removed here,
    /// zeroed there" is exactly what a reader needs to see.
    #[test]
    fn one_tag_two_actions_are_two_rows() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance("1.2.3", &[(PATIENT_NAME, 0, Action::Zero)], &[]));
        run.add(&instance(
            "1.2.4",
            &[(PATIENT_NAME, 0, Action::Remove)],
            &[],
        ));
        assert_eq!(run.rows().len(), 2);
    }

    #[test]
    fn rows_are_ordered_by_reach() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance("1.2.3", &[(REF_SOP_UID, 0, Action::NewUid)], &[]));
        for i in 0..2 {
            run.add(&instance(
                &format!("1.2.{i}"),
                &[(PATIENT_NAME, 0, Action::Zero)],
                &[],
            ));
        }
        let rows = run.rows();
        assert_eq!(
            rows[0].0, PATIENT_NAME,
            "the widest-reaching row comes first"
        );
    }

    #[test]
    fn notes_are_deduplicated_with_counts() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        for i in 0..4 {
            run.add(&instance(
                &format!("1.2.{i}"),
                &[],
                &["rule line 3 did not resolve"],
            ));
        }
        run.add(&instance("1.2.9", &[], &["one-off"]));
        let notes = run.note_rows();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0], ("rule line 3 did not resolve", 4));
        assert_eq!(notes[1], ("one-off", 1));
    }

    #[test]
    fn failures_are_counted_apart_from_writes() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance("1.2.3", &[(PATIENT_NAME, 0, Action::Zero)], &[]));
        run.add_failure(
            "1.2.4".into(),
            NotWritten::Unreadable("open: no such file".into()),
        );
        assert_eq!(run.instances_written, 1);
        assert_eq!(run.instances_failed, 1);
        assert_eq!(run.failures.len(), 1);
    }

    /// The report must never carry a value. `DeidChange` has no field for one,
    /// so this pins the rendered output instead: a report built from changes
    /// whose lengths differ still shows only counts and lengths.
    /// A Strict run's report names who ran it, where and when, says what the
    /// preset refused, and renders as a PDF.
    #[test]
    fn strict_report_carries_the_audit_lines() {
        let mut run = RunReport::new(
            "2026-10-14 09:00:00".into(),
            "Strict (locked)".into(),
            vec![(
                "113100".into(),
                "Basic Application Confidentiality Profile".into(),
            )],
        );
        run.add(&instance("1.2.3", &[(PATIENT_NAME, 0, Action::Zero)], &[]));
        run.audit = Some(RunAudit {
            operator: r"CLINIC\jdoe".into(),
            workstation: "WS-RT-07".into(),
            finished: "2026-10-14 09:05:12 +02:00".into(),
        });
        let md = run.to_markdown();
        assert!(md.contains(r"**Operator:** CLINIC\jdoe"), "{md}");
        assert!(md.contains("**Workstation:** WS-RT-07"));
        assert!(md.contains("**Finished:** 2026-10-14 09:05:12 +02:00"));
        assert!(md.contains("Strict preset did not write"));
        assert!(run.to_pdf().starts_with(b"%PDF-"));

        // Without the audit, none of it.
        run.audit = None;
        let md = run.to_markdown();
        assert!(!md.contains("Operator"));
        assert!(md.contains("**Run:** 2026-10-14 09:00:00"));
        assert!(!md.contains("Regulatory reference"));
    }

    /// The regulatory section maps the run onto HIPAA Safe Harbor and the
    /// GDPR with this run's numbers, and says it certifies nothing.
    #[test]
    fn strict_report_has_the_regulatory_section() {
        let mut run = RunReport::new(
            "2026-10-14 09:00:00".into(),
            "Strict (locked)".into(),
            vec![],
        );
        run.audit = Some(RunAudit {
            operator: r"CLINIC\jdoe".into(),
            workstation: "WS-RT-07".into(),
            finished: "2026-10-14 09:05:12 +02:00".into(),
        });
        let mut job = crate::model::deface::DefaceJob::default();
        job.coverage.insert(
            "1".into(),
            crate::model::deface::ForCoverage::NoFace { confirmed: true },
        );
        run.deface = Some(DefaceSummary::new(&job, vec![]));
        run.add_failure(
            "1.2.5".into(),
            refused(RefusalKind::BurnedIn, "Burned In Annotation is YES"),
        );
        run.add_failure(
            "1.2.6".into(),
            refused(
                RefusalKind::FaceNotDefaced,
                "the image may show the face and was not defaced",
            ),
        );

        let md = run.to_markdown();
        let section = &md[md.find("## Regulatory reference").expect("section")..];
        for expected in [
            "164.514(b)(2)",
            "(Q) Full-face photographs",
            "1 confirmed in the viewer by the operator",
            "1 instance(s) not written because they were not defaced",
            "(1 instance(s))",
            "Art. 25",
            r"operator CLINIC\jdoe, workstation WS-RT-07",
            "does not certify compliance",
        ] {
            assert!(
                section.contains(expected),
                "missing {expected:?} in {section}"
            );
        }
        assert!(
            !md.contains("1.2.5") && !md.contains("1.2.6"),
            "the report travels with the output and names no original UID"
        );
        assert!(run.to_pdf().starts_with(b"%PDF-"));
    }

    #[test]
    fn markdown_has_the_sections_and_no_values() {
        let mut run = RunReport::new(
            "2026-09-02 17:00:00".into(),
            "Research".into(),
            vec![(
                "113100".into(),
                "Basic Application Confidentiality Profile".into(),
            )],
        );
        run.add(&instance(
            "1.2.3",
            &[(PATIENT_NAME, 0, Action::Zero)],
            &["rule line 2: no such sequence"],
        ));
        run.add_failure(
            "1.2.840.99.4".into(),
            NotWritten::Unreadable(r"open C:\temp\1.2.840.99.4.dcm: no such file".into()),
        );
        run.destination = std::path::Path::new("exports")
            .join("Doe_John")
            .join("study.zip")
            .display()
            .to_string();
        let md = run.to_markdown();
        assert!(md.contains("- **Destination:** study.zip\n"), "{md}");
        assert!(md.contains(&format!(
            "- **Software:** DICOM Browser {} (IHE-RO Tooling)\n",
            env!("CARGO_PKG_VERSION")
        )));
        assert!(!md.contains("Doe_John"), "no path: {md}");

        assert!(md.contains("# De-identification run report"));
        assert!(md.contains("2026-09-02 17:00:00"));
        assert!(md.contains("Research"));
        assert!(md.contains("113100"));
        assert!(md.contains("(0010,0010)"));
        assert!(md.contains("PatientName"), "keywords are resolved: {md}");
        assert!(md.contains("## Notes"));
        assert!(md.contains("rule line 2: no such sequence"));
        assert!(md.contains("## Not included"));
        assert!(md.contains("| the retrieved copy could not be read | 1 |"));
        assert!(!md.contains("1.2.840.99.4"), "no UID: {md}");
        assert!(!md.contains(r"C:\temp"), "no path: {md}");
        assert!(
            md.contains("quotes no other attribute value"),
            "the closing caveat is part of the report"
        );
    }

    /// The written instances are listed by their new identity, nested patient
    /// → study → series → instance; the original UIDs appear nowhere.
    #[test]
    fn markdown_lists_the_written_instances_as_a_tree() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        for (i, series) in ["2.25.20", "2.25.20", "2.25.21"].iter().enumerate() {
            let mut report = instance(&format!("1.2.840.7.{i}"), &[], &[]);
            report.new_sop_uid = format!("2.25.3{i}");
            report.new_patient_name = "ANON^1".into();
            report.new_study_uid = "2.25.10".into();
            report.new_series_uid = (*series).into();
            report.modality = "CT".into();
            report.sop_class_uid = "1.2.840.10008.5.1.4.1.1.2".into();
            run.add(&report);
        }
        let md = run.to_markdown();
        let section = &md[md.find("## De-identified instances").expect("section")..];
        assert!(
            section.contains(
                "- Patient: ANON^1\n  - Study: 2.25.10\n    - Series: 2.25.20 (2 instance(s))\n      \
                 - 2.25.30 — CT, CT Image Storage\n      - 2.25.31 — CT, CT Image Storage\n    \
                 - Series: 2.25.21 (1 instance(s))\n      - 2.25.32 — CT, CT Image Storage\n"
            ),
            "{section}"
        );
        assert!(!md.contains("1.2.840.7."), "no original UID: {md}");
    }

    /// The reasons the report may carry into the output name no UID and no
    /// path, and refusals with the same reason are counted together.
    #[test]
    fn failure_reasons_carry_no_uid() {
        assert_eq!(
            failure_reason(&refused(
                RefusalKind::BurnedIn,
                "Burned In Annotation is YES"
            )),
            "Burned In Annotation is YES"
        );
        assert_eq!(
            failure_reason(&defacing(
                DefaceFailureKind::NotCovered,
                "frame of reference …99.7 is not covered by the defacing job"
            )),
            "defacing: frame of reference (UID) is not covered by the defacing job"
        );
        assert_eq!(
            failure_reason(&refused(
                RefusalKind::TooDeep,
                "see 1.2.840.10008.5.1.4.1.1.7."
            )),
            "see (UID)."
        );
        assert_eq!(
            failure_reason(&defacing(
                DefaceFailureKind::Other,
                "ROI 3: plane at 1.5 mm …"
            )),
            "defacing: ROI 3: plane at 1.5 mm …"
        );
        assert_eq!(
            failure_reason(&NotWritten::Unwritable(
                r"writing D:\out\x.dcm.part: disk full".into()
            )),
            "the file could not be written"
        );

        let mut run = RunReport::new("now".into(), "Strict (locked)".into(), vec![]);
        run.add_failure(
            "1.2.5".into(),
            refused(RefusalKind::BurnedIn, "Burned In Annotation is YES"),
        );
        run.add_failure(
            "1.2.6".into(),
            refused(RefusalKind::BurnedIn, "Burned In Annotation is YES"),
        );
        assert_eq!(
            run.failure_reasons(),
            vec![("Burned In Annotation is YES".to_owned(), 2)]
        );
    }

    /// A clean run has nothing to say under Notes or Failures, and saying
    /// nothing is better than an empty heading.
    #[test]
    fn markdown_omits_empty_sections() {
        let mut run = RunReport::new("now".into(), "Full".into(), vec![]);
        run.add(&instance("1.2.3", &[(PATIENT_NAME, 0, Action::Zero)], &[]));
        let md = run.to_markdown();
        assert!(!md.contains("## Notes"));
        assert!(!md.contains("## Not included"));
    }

    /// Test 30 (plan-57): the defacing section lists coverage, geometry and
    /// counts, shortens FoR UIDs, and quotes no attribute values.
    #[test]
    fn report_section() {
        use crate::model::deface::{CutPlane, DefaceJob, DefaceSpec, FillPolicy, ForCoverage};

        let spec = DefaceSpec {
            frame_of_reference_uid: "1.2.840.10008.99.3.7".into(),
            plane: Some(CutPlane {
                point: [0.0, -80.0, 10.0],
                normal: [0.0, -1.0, 0.0],
            }),
            block: None,
            fill: FillPolicy::Air,
        };
        let mut job = DefaceJob::default();
        job.coverage.insert(
            "1.2.840.10008.99.3.7".into(),
            ForCoverage::Authored(spec.clone()),
        );
        job.coverage.insert(
            "1.2.840.10008.99.9.1".into(),
            ForCoverage::Registered {
                spec,
                from_for: "1.2.840.10008.99.3.7".into(),
                via_regs: vec!["1.2.3".into()],
            },
        );
        job.coverage
            .insert("1.2.840.10008.99.4.4".into(), ForCoverage::WriteUnmasked);

        let codes = vec![
            ("113100".to_owned(), "Basic".to_owned()),
            (
                "113102".to_owned(),
                "Clean Recognizable Visual Features".to_owned(),
            ),
        ];
        let mut run = RunReport::new("now".into(), "Full".into(), vec![codes[0].clone()]);
        run.deface = Some(DefaceSummary::new(&job, codes));
        let mut masked = instance("1.2.1", &[(PATIENT_NAME, 0, Action::Zero)], &[]);
        masked.deface = DefaceOutcome::Masked { pixels: 1234 };
        run.add(&masked);
        let mut clipped = instance("1.2.2", &[], &[]);
        clipped.deface = DefaceOutcome::Clipped {
            contours_cut: 7,
            contours_removed: 2,
        };
        run.add(&clipped);
        let mut seg = instance("1.2.3", &[], &[]);
        seg.deface = DefaceOutcome::SegClipped {
            frames: 12,
            voxels: 900,
        };
        run.add(&seg);
        let mut unmasked = instance("1.2.4", &[], &[]);
        unmasked.deface = DefaceOutcome::WrittenUnmasked("no plane geometry".into());
        run.add(&unmasked);

        let md = run.to_markdown();
        assert!(md.contains("## Defacing"), "{md}");
        assert!(
            !md.contains("3.7") && !md.contains("9.1"),
            "FoR UIDs are not named"
        );
        assert!(md.contains("| 1 | Authored |"));
        assert!(md.contains("| 2 | Write unmasked |"));
        assert!(md.contains("| 3 | Registered from frame 1 via 1 rigid REG(s) |"));
        assert!(md.contains("Write unmasked"));
        assert!(md.contains("cut plane: point (0.0, -80.0, 10.0) mm"));
        assert!(md.contains("| Images masked | 1 (1234 pixels) |"));
        assert!(md.contains("7 contours cut, 2 removed"));
        assert!(md.contains("12 frames touched, 900 voxels"));
        assert!(md.contains("Written unmasked — no plane geometry | 1"));
        assert!(
            md.contains("- `113100` Basic: claimed by all objects\n"),
            "{md}"
        );
        assert!(md.contains(
            "- `113102` Clean Recognizable Visual Features: claimed by defaced objects\n"
        ));
        assert!(!md.contains("Codes claimed"));
    }

    /// The whole Strict report of a run that failed in every way the worker
    /// records, against the snapshot taken before the failures became typed.
    #[test]
    fn a_run_with_every_failure_kind_reports_as_before() {
        let mut run = RunReport::new(
            "2026-10-14 09:00:00".into(),
            "Strict (locked)".into(),
            vec![],
        );
        run.audit = Some(RunAudit {
            operator: r"CLINIC\jdoe".into(),
            workstation: "WS-RT-07".into(),
            finished: "2026-10-14 09:05:12 +02:00".into(),
        });
        run.add(&instance("1.2.3", &[(PATIENT_NAME, 0, Action::Zero)], &[]));
        run.deface = Some(DefaceSummary::new(
            &crate::model::deface::DefaceJob::default(),
            vec![],
        ));
        for (sop, error, _) in super::failure_fixture() {
            run.add_failure(sop.into(), error);
        }
        let md = run.to_markdown();
        if std::env::var_os("UPDATE_REPORT_SNAPSHOT").is_some() {
            std::fs::write(
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/src/dicomhelper/deident/testdata/failures_report.md"
                ),
                &md,
            )
            .unwrap();
        }
        assert_eq!(md, include_str!("testdata/failures_report.md"));
    }

    /// A typed failure still reads exactly as the string it replaced: in the
    /// log, in the tab's instance list, in the report's appendix.
    #[test]
    fn a_typed_failure_displays_as_the_old_text() {
        for (sop, error, text) in super::failure_fixture() {
            assert_eq!(error.to_string(), text, "{sop}");
        }
    }
}
