//! DICOM de-identification engine (DICOM PS3.15 Annex E).
//!
//! [`Deidentifier`] turns one object into a de-identified copy. It is
//! configured once per job with a [`DeidConfig`] and a [`UidSource`] shared by
//! every instance of that job, then applied to each object in turn.
//!
//! # What this is not
//!
//! Pixel data is **not** cleaned of burned-in text: annotations survive (the
//! Strict preset refuses objects likely to carry them instead). A job
//! with a [`DefaceJob`] removes the face (plan-57), nothing else. Structured
//! content is treated as ordinary attributes, not parsed for free-text PHI;
//! only a content item's TextValue is replaced, since the table omits it.
//! This is not a certified de-identifier — its output must be reviewed before
//! release.
//!
//! # Pipeline
//!
//! The order is the contract the tests pin (plan-33 §8). The steps this module
//! implements today are marked; the rest arrive with later phases and slot in
//! at the numbered positions.
//!
//! 1. **Snapshot** the original identity
//! 2. **Private attributes** — remove, or keep the Table E.3.10-1 safe blocks
//! 3. **Profile actions** — walk depth-first, apply `X`/`Z`/`D`/`U`/`K`
//!
//!    3b. **Strict only** — empty unlisted `PN`, remove unlisted free text
//! 4. **UID sweep** — map every remaining `UI` value the exclusions allow
//! 5. **Dates** — shift `DA`/`DT` by the job offset
//! 6. **Identity overrides** — name, id, birth date, other ids
//! 7. **Custom rules** — the path language of §6, in file order
//!
//!    7a. **Deface** — mask images, clip RTSTRUCT and SEG (plan-57), decided
//!    from the original object at step 1
//!
//!    7b. **Strict only** — refuse an object whose Patient ID pseudonym
//!    contains the original, that may carry burned-in text, or that may show
//!    the face and was not defaced
//! 8. **Provenance stamp**
//! 9. **File meta**
//! 10. **Report**

pub mod changes;
pub mod config;
pub mod dates;
pub mod deface;
pub mod deface_rt;
pub mod private;
pub mod profile;
pub mod report;
pub mod report_dicom;
pub mod report_pdf;
pub mod rules;
pub mod strict;
pub mod uids;

use std::sync::Arc;

use dicom_core::value::DataSetSequence;
use dicom_core::value::Value as DicomValue;
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::mem::{InMemDicomObject, InMemFragment};
use dicom_object::{DefaultDicomObject, FileMetaTable};

use crate::model::deface::DefaceJob;

pub use changes::{ChangeAction, ChangeRow};
pub use config::{
    BirthDateMode, DateMode, DeidConfig, DeidProfile, DeidProfiles, JobMode, Preset, PrivateMode,
    ReplaceMode, UidMode,
};
pub use dates::DatePolicy;
pub use private::SafePrivateList;
pub use profile::{Action, ProfileOptions, ProfileTable};
pub use report::{
    AttributeSummary, DefaceOutcome, DefaceSummary, DeidChange, DeidReport, RunAudit, RunReport,
};
pub use rules::{Rule, RuleError};
pub use uids::UidMapper;

const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_MODALITY: Tag = Tag(0x0008, 0x0060);
const TAG_PATIENT_NAME: Tag = Tag(0x0010, 0x0010);
const TAG_PATIENT_ID: Tag = Tag(0x0010, 0x0020);
const TAG_PATIENT_BIRTH_DATE: Tag = Tag(0x0010, 0x0030);
const TAG_STUDY_INSTANCE_UID: Tag = Tag(0x0020, 0x000D);
const TAG_SERIES_INSTANCE_UID: Tag = Tag(0x0020, 0x000E);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);
const TAG_ACCESSION_NUMBER: Tag = Tag(0x0008, 0x0050);
const TAG_STUDY_ID: Tag = Tag(0x0020, 0x0010);
const TAG_OTHER_PATIENT_IDS: Tag = Tag(0x0010, 0x1000);
const TAG_OTHER_PATIENT_IDS_SEQ: Tag = Tag(0x0010, 0x1002);
const TAG_PATIENT_IDENTITY_REMOVED: Tag = Tag(0x0012, 0x0062);
const TAG_DEIDENTIFICATION_METHOD: Tag = Tag(0x0012, 0x0063);
const TAG_DEIDENTIFICATION_METHOD_CODE_SEQ: Tag = Tag(0x0012, 0x0064);
const TAG_ORIGINAL_ATTRIBUTES_SEQ: Tag = Tag(0x0400, 0x0561);
const TAG_CODE_VALUE: Tag = Tag(0x0008, 0x0100);
const TAG_CODING_SCHEME_DESIGNATOR: Tag = Tag(0x0008, 0x0102);
const TAG_CODE_MEANING: Tag = Tag(0x0008, 0x0104);
const TAG_CONTRIBUTING_EQUIPMENT_SEQ: Tag = Tag(0x0018, 0xA001);
const TAG_MANUFACTURER: Tag = Tag(0x0008, 0x0070);
const TAG_MANUFACTURER_MODEL_NAME: Tag = Tag(0x0008, 0x1090);
const TAG_SOFTWARE_VERSIONS: Tag = Tag(0x0018, 0x1020);
const TAG_CONTRIBUTION_DESCRIPTION: Tag = Tag(0x0018, 0xA003);
const TAG_PURPOSE_OF_REFERENCE_CODE_SEQ: Tag = Tag(0x0040, 0xA170);
const TAG_TEXT_VALUE: Tag = Tag(0x0040, 0xA160);
const TAG_CONTENT_SEQUENCE: Tag = Tag(0x0040, 0xA730);
const TAG_LONGITUDINAL_TEMPORAL_INFO_MODIFIED: Tag = Tag(0x0028, 0x0303);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const TAG_FLOAT_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0008);
const TAG_DOUBLE_FLOAT_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0009);

/// Guards against a pathologically nested dataset costing the worker its stack.
/// Real objects nest a handful of levels; anything past this is malformed, and
/// an object with anything past it is refused: what lies below was not looked
/// at, so it cannot be written as de-identified.
const MAX_SEQUENCE_DEPTH: u8 = 32;
const TOO_DEEP: &str = "sequences are nested deeper than 32 levels; what lies below was not \
                        processed";

// ---------------------------------------------------------------------------
// UID source
// ---------------------------------------------------------------------------

/// Supplies the replacement UIDs for the `U` action.
///
/// A job shares one implementation across every instance (and, once retrieval
/// runs in parallel, across threads), which is what makes references survive:
/// an RTSTRUCT's `ReferencedSOPInstanceUID` and the image it points at map to
/// the same new value. [`UidMapper`] is the consistent implementation;
/// [`RetainUids`] is the identity one used for `UidMode::Retain`.
///
/// An implementation **must be idempotent**: a value it has already issued maps
/// to itself. An attribute the profile table marks `U` passes through both the
/// profile stage and the UID sweep, while one the table does not list passes
/// only through the sweep, and the two must agree.
pub trait UidSource: Send + Sync {
    fn map_uid(&self, original: &str) -> String;
}

/// Identity mapping — the PS3.15 *Retain UIDs Option*.
#[derive(Debug, Default, Clone, Copy)]
pub struct RetainUids;

impl UidSource for RetainUids {
    fn map_uid(&self, original: &str) -> String {
        original.to_owned()
    }
}

// ---------------------------------------------------------------------------
// De-identification method codes (PS3.16 CID 7050)
// ---------------------------------------------------------------------------

/// `(code value, code meaning)` pairs, coding scheme `DCM`.
const CODE_BASIC: (&str, &str) = ("113100", "Basic Application Confidentiality Profile");
const CODE_RETAIN_FULL_DATES: (&str, &str) = (
    "113106",
    "Retain Longitudinal Temporal Information Full Dates Option",
);
const CODE_RETAIN_MODIF_DATES: (&str, &str) = (
    "113107",
    "Retain Longitudinal Temporal Information Modified Dates Option",
);
const CODE_RETAIN_PAT_CHARS: (&str, &str) = ("113108", "Retain Patient Characteristics Option");
const CODE_RETAIN_DEV_ID: (&str, &str) = ("113109", "Retain Device Identity Option");
const CODE_RETAIN_UIDS: (&str, &str) = ("113110", "Retain UIDs Option");
const CODE_RETAIN_SAFE_PRIVATE: (&str, &str) = ("113111", "Retain Safe Private Option");
const CODE_RETAIN_INST_ID: (&str, &str) = ("113112", "Retain Institution Identity Option");

/// Purpose of Reference for this engine's Contributing Equipment item
/// (PS3.15 E.1.1, CID 7005).
const CODE_DEIDENTIFYING_EQUIPMENT: (&str, &str) = ("109104", "De-identifying Equipment");
const EQUIPMENT_MANUFACTURER: &str = "IHE-RO Tooling";
const EQUIPMENT_MODEL_NAME: &str = "DICOM Browser";

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

/// What the object said before anything was changed (pipeline step 1).
///
/// The identity stage needs it because the profile has already zeroed these
/// attributes by the time it runs: *keeping* a birth date means putting the
/// original back, not leaving it alone.
#[derive(Debug, Clone, Default)]
struct Snapshot {
    sop_uid: String,
    birth_date: String,
    patient_id: String,
    /// The Strict preset's questions, answered before the profile rewrites
    /// the attributes they read ([`strict`]).
    face_risk: strict::FaceRisk,
    burned_in_risk: Option<String>,
    encapsulated_document: bool,
    /// Anything defacing has a view on: an image, RTSTRUCT or SEG.
    defaceable: bool,
    /// The original frame of reference a defacing job is keyed by — the UID
    /// sweep replaces it long before the Strict checks run.
    for_uid: String,
}

impl Snapshot {
    fn of(obj: &DefaultDicomObject) -> Self {
        Self {
            sop_uid: string_at(obj, TAG_SOP_INSTANCE_UID),
            birth_date: string_at(obj, TAG_PATIENT_BIRTH_DATE),
            patient_id: string_at(obj, TAG_PATIENT_ID),
            face_risk: strict::face_risk(obj),
            burned_in_risk: strict::burned_in_risk(obj),
            encapsulated_document: strict::is_encapsulated_document(obj),
            defaceable: deface::classify(obj) != deface::ObjectKind::NotApplicable,
            for_uid: string_at(obj, TAG_FRAME_OF_REFERENCE_UID),
        }
    }
}

pub struct Deidentifier {
    config: DeidConfig,
    /// Modify skips the profile table and the provenance stamp, and records
    /// values in the report (plan-56).
    mode: JobMode,
    options: ProfileOptions,
    dates: DatePolicy,
    table: &'static ProfileTable,
    safe_private: &'static SafePrivateList,
    uids: Arc<dyn UidSource>,
    /// False when `UidMode::Retain` is in effect, so the UID sweep is skipped
    /// rather than run as an identity mapping over every element.
    remap_uids: bool,
    /// The parsed custom rules, in file order.
    rules: Vec<Rule>,
    /// `${today}` — fixed when the job starts so every instance agrees.
    job_date: String,
    /// The defacing geometry per frame of reference (plan-57), if any.
    deface: Option<DefaceJob>,
    /// The locked preset is in effect: its checks run, and an object that
    /// fails one is refused (see [`strict`]).
    strict: bool,
}

impl Deidentifier {
    /// `dates` is the *resolved* policy. `DateMode::ShiftToAnchor` needs the
    /// scope's earliest study date and `ShiftRandom` needs the patient id, and
    /// neither is knowable from one object, so the caller resolves them once
    /// per job with [`DatePolicy::resolve`].
    /// Fails when a custom rule does not parse. Refusing to build an engine is
    /// deliberate: running a job while silently ignoring a rule the operator
    /// wrote would be worse than not running it at all.
    pub fn new(
        config: DeidConfig,
        uids: Arc<dyn UidSource>,
        dates: DatePolicy,
    ) -> Result<Self, Vec<RuleError>> {
        // The lock holds however the config got here — a saved profile or an
        // edited export file can claim Strict with anything in it.
        let config = config.enforce_strict();
        let strict = config.is_strict();
        let (rules, rule_errors) = parse_job_rules(&config);
        if !rule_errors.is_empty() {
            return Err(rule_errors);
        }
        let mode = config.mode;
        let remap_uids = !matches!(config.uids, UidMode::Retain);
        let mut options = config.profile_options();

        // The *resolved* policy is the single source of truth for the two date
        // columns. Taking them from `config.dates` instead would open a hole:
        // a `ShiftToAnchor` that failed to resolve degrades to `Profile`, and
        // if the table still thought Modified Dates were on it would keep every
        // date for a stage that is no longer going to shift them.
        options.retain_longitudinal_full_dates = matches!(dates, DatePolicy::Keep);
        options.retain_longitudinal_modified_dates = matches!(dates, DatePolicy::Shift(_));

        Ok(Self {
            config,
            mode,
            options,
            dates,
            table: ProfileTable::shipped(),
            safe_private: SafePrivateList::shipped(),
            uids,
            remap_uids,
            rules,
            job_date: chrono::Local::now().format("%Y%m%d").to_string(),
            deface: None,
            strict,
        })
    }

    /// Add a defacing job (plan-57). Refused with *Retain UIDs* — changed
    /// pixels and contours need a new SOP Instance UID, and silently forcing
    /// one would break that option's meaning (§4.1) — and in Modify mode,
    /// where nothing is claimed and a pixel edit without provenance has no
    /// place (§4.5).
    pub fn with_deface(mut self, job: Option<DefaceJob>) -> Result<Self, String> {
        if job.is_some() {
            if !self.remap_uids {
                return Err("defacing cannot be combined with Retain UIDs".to_owned());
            }
            if self.mode != JobMode::Deidentify {
                return Err("defacing is only available when de-identifying".to_owned());
            }
        }
        self.deface = job;
        Ok(self)
    }

    /// The defacing job, if any.
    pub fn deface_job(&self) -> Option<&DefaceJob> {
        self.deface.as_ref()
    }

    /// The parsed rules, for the tab to show what will run.
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    pub fn config(&self) -> &DeidConfig {
        &self.config
    }

    /// The `(patient_id, patient_name)` the job writes, as the output folder
    /// names need them. `Remove` leaves the attribute empty in the object, so
    /// the folder name falls back to a fixed placeholder rather than an empty
    /// path component.
    pub fn replacement_identity(&self) -> (String, String) {
        let value = |mode: &ReplaceMode, fallback: &str| match mode {
            ReplaceMode::Fixed(v) if !v.trim().is_empty() => v.trim().to_owned(),
            _ => fallback.to_owned(),
        };
        (
            value(&self.config.patient_id, "ANONYMOUS"),
            value(&self.config.patient_name, "ANONYMOUS"),
        )
    }

    /// De-identify `obj` in place, returning what changed.
    pub fn apply(&self, obj: &mut DefaultDicomObject) -> DeidReport {
        // Step 1 — snapshot, before anything is touched. Defacing is decided
        // here too: it is keyed by the original FrameOfReferenceUID, which the
        // UID sweep is about to replace.
        let snapshot = Snapshot::of(obj);
        let deface = self.deface.as_ref().map(|job| deface::prepare(job, obj));
        let mut report = DeidReport {
            original_sop_uid: snapshot.sop_uid.clone(),
            ..Default::default()
        };

        // Step 2 — private attributes.
        self.remove_private(obj, 0, &mut report);

        // Step 3 — profile actions. Modify mode applies no profile: nothing
        // changes that the user did not configure (plan-56 §1.1).
        if self.mode == JobMode::Deidentify {
            self.apply_profile(obj, 0, &mut report);
            // Step 3b — Strict: what the table does not list cannot carry a
            // name or free text either.
            if self.strict {
                self.strip_unlisted_text(obj, 0, false, &mut report);
            }
        }

        // Step 4 — UID sweep: anything with VR `UI` the table did not list.
        if self.remap_uids {
            self.sweep_uids(obj, 0, &mut report);
        }

        // Step 5 — dates.
        if let DatePolicy::Shift(days) = self.dates {
            self.shift_dates(obj, days, 0, &mut report);
        }

        // Step 6 — identity overrides, which always win over the profile.
        self.apply_identity(obj, &snapshot, &mut report);

        // Step 7 — custom rules, last, so a rule always wins.
        self.apply_rules(obj, &mut report);

        // Step 7a — deface. A failure is reported and the caller must not
        // write the object: unmasked under a job that claims defacing is the
        // worst outcome there is.
        let mut claim = None;
        if let Some(prepared) = &deface {
            let (outcome, c) = deface::execute(prepared, obj);
            report.deface = outcome;
            claim = c;
        }

        // Step 7b — Strict refuses what it cannot vouch for.
        if self.strict {
            self.check_strict(&snapshot, &mut report);
        }

        report.new_sop_uid = string_at(obj, TAG_SOP_INSTANCE_UID);
        report.new_patient_name = string_at(obj, TAG_PATIENT_NAME);
        report.new_study_uid = string_at(obj, TAG_STUDY_INSTANCE_UID);
        report.new_series_uid = string_at(obj, TAG_SERIES_INSTANCE_UID);
        report.modality = string_at(obj, TAG_MODALITY);
        report.sop_class_uid = string_at(obj, TAG_SOP_CLASS_UID);
        match self.mode {
            JobMode::Deidentify => {
                // Step 8 — provenance.
                self.stamp_provenance(obj, claim.as_ref());
                // Step 9 — file meta follows the (possibly new) SOP Instance
                // UID, and the fields that can carry site information go.
                update_file_meta(obj.meta_mut(), &report.new_sop_uid);
            }
            JobMode::Modify => {
                // No stamp: a modification claims nothing about identity. The
                // file meta follows a SOP Instance UID the run replaced — the
                // file is then a new instance — and is otherwise left as read.
                if report.new_sop_uid != snapshot.sop_uid && !report.new_sop_uid.is_empty() {
                    let meta = obj.meta_mut();
                    meta.media_storage_sop_instance_uid = report.new_sop_uid.clone();
                    meta.update_information_group_length();
                }
            }
        }

        report
    }

    /// Modify or de-identify.
    pub fn mode(&self) -> JobMode {
        self.mode
    }

    // ── Step 2 ────────────────────────────────────────────────────────────

    /// Remove private attributes, recursively.
    ///
    /// The Private Creator values are read for the whole data set first: once a
    /// creator is gone the elements of its block can no longer be attributed to
    /// a vendor, and an unattributable private element can never be judged safe.
    fn remove_private(&self, ds: &mut InMemDicomObject, depth: u8, report: &mut DeidReport) {
        if depth > MAX_SEQUENCE_DEPTH {
            report.refuse(TOO_DEEP);
            return;
        }
        let mode = self.config.private;

        let mut creators = private::CreatorMap::new();
        for element in ds.iter() {
            let tag = element.header().tag;
            if private::is_private_creator(tag)
                && let Ok(value) = element.value().to_str()
            {
                creators.insert(
                    (tag.group(), (tag.element() & 0x00FF) as u8),
                    value.trim().to_owned(),
                );
            }
        }

        let tags: Vec<Tag> = ds.iter().map(|e| e.header().tag).collect();
        for tag in tags {
            if private::is_private_group(tag.group())
                && !private::keep_private(tag, mode, &creators, self.safe_private)
            {
                let before_len = ds.get(tag).map(|e| value_len(e.value())).unwrap_or(0);
                ds.remove_element(tag);
                report.record(tag, depth, Action::Remove, before_len, 0);
                continue;
            }
            // Only descend into what survives — an odd-group sequence that was
            // just removed took its contents with it.
            let is_sequence = ds
                .get(tag)
                .is_some_and(|e| matches!(e.value(), DicomValue::Sequence(_)));
            if is_sequence {
                ds.update_value(tag, |value| {
                    if let Some(items) = value.items_mut() {
                        for item in items.iter_mut() {
                            self.remove_private(item, depth + 1, report);
                        }
                    }
                });
            }
        }
    }

    // ── Step 3 ────────────────────────────────────────────────────────────

    /// Walk `ds` depth-first. Sequences are descended into **before** the
    /// parent's own action is considered, so an `X` on a sequence still removes
    /// the whole thing, and an action inside a sequence that survives is
    /// applied either way.
    fn apply_profile(&self, ds: &mut InMemDicomObject, depth: u8, report: &mut DeidReport) {
        if depth > MAX_SEQUENCE_DEPTH {
            log::warn!("de-identification stopped at nesting depth {depth}");
            report.refuse(TOO_DEEP);
            return;
        }
        // Snapshot the tags: the dataset is mutated inside the loop.
        let tags: Vec<Tag> = ds.iter().map(|e| e.header().tag).collect();

        for tag in tags {
            let Some(element) = ds.get(tag) else { continue };
            let vr = element.header().vr();

            if matches!(element.value(), DicomValue::Sequence(_)) {
                ds.update_value(tag, |value| {
                    if let Some(items) = value.items_mut() {
                        for item in items.iter_mut() {
                            self.apply_profile(item, depth + 1, report);
                        }
                    }
                });
            }

            let action = match self.table.action(tag, &self.options) {
                Some(action) => action,
                // Table E.1-1 lags the dictionary: newer date attributes are
                // not listed and would keep their real values. With no
                // temporal option in effect they are treated as `X/D`, the way
                // the UID sweep covers unlisted UIDs. A retained safe private
                // block is kept as the operator chose.
                None if matches!(vr, VR::DA | VR::DT)
                    && !self.dates.retains_dates()
                    && !private::is_private_group(tag.group()) =>
                {
                    Action::Dummy
                }
                None => continue,
            };
            let Some(element) = ds.get(tag) else { continue };
            let before_len = value_len(element.value());

            match action {
                // `Shifted` is a report-only action; the table never yields it.
                Action::Keep | Action::Shifted => continue,
                Action::Remove => {
                    ds.remove_element(tag);
                    report.record(tag, depth, action, before_len, 0);
                }
                Action::Zero => {
                    let replacement = zero_value(vr);
                    let after_len = value_len(&replacement);
                    ds.put(DataElement::new(tag, vr, replacement));
                    report.record(tag, depth, action, before_len, after_len);
                }
                // Emptying Content Sequence would leave an SR or KOS without
                // its content tree — a KOS without its IMAGE items references
                // nothing. The recursion above has already applied the table
                // to every content item (UIDs mapped; date, time, datetime and
                // person name values replaced), so the tree is kept and only
                // the free text the table does not list is replaced.
                Action::Dummy if tag == TAG_CONTENT_SEQUENCE && vr == VR::SQ => {
                    ds.update_value(tag, |value| {
                        if let Some(items) = value.items_mut() {
                            for item in items.iter_mut() {
                                self.dummy_text_value(item, depth + 1, report);
                            }
                        }
                    });
                }
                Action::Dummy => {
                    let current = element.value().to_str().unwrap_or_default().into_owned();
                    let replacement = self.dummy_value(vr, &current);
                    let after_len = value_len(&replacement);
                    // A VR with no sensible non-empty dummy degrades to `Z`,
                    // which is reported as what actually happened.
                    let effective = if after_len == 0 { Action::Zero } else { action };
                    ds.put(DataElement::new(tag, vr, replacement));
                    report.record(tag, depth, effective, before_len, after_len);
                }
                Action::NewUid => {
                    // Table E.1-1 marks a few *sequences* `X/Z/U*` — the
                    // footnote means the UIDs inside them are replaced, not
                    // that the sequence becomes a UID. The recursion above has
                    // already done that, so leave the sequence alone.
                    if vr == VR::SQ {
                        continue;
                    }
                    let current = element.value().to_str().unwrap_or_default().into_owned();
                    if current.trim().is_empty() {
                        continue;
                    }
                    let mapped = self.uids.map_uid(current.trim());
                    let after_len = mapped.len();
                    ds.put(DataElement::new(
                        tag,
                        vr,
                        DicomValue::from(PrimitiveValue::from(mapped)),
                    ));
                    report.record(tag, depth, action, before_len, after_len);
                }
            }
        }
    }

    /// Replace a content item's TextValue (0040,A160) with the `UT` dummy.
    /// Table E.1-1 does not list it, so nothing else touches it outside
    /// Strict, and a TEXT item cannot lose it: it is Type 1 there. Nested
    /// content items are reached by `apply_profile`'s own recursion, which
    /// meets their Content Sequence one level down.
    fn dummy_text_value(&self, item: &mut InMemDicomObject, depth: u8, report: &mut DeidReport) {
        let Some(element) = item.get(TAG_TEXT_VALUE) else {
            return;
        };
        let vr = element.header().vr();
        let before_len = value_len(element.value());
        let replacement = self.dummy_value(vr, "");
        let after_len = value_len(&replacement);
        let effective = if after_len == 0 {
            Action::Zero
        } else {
            Action::Dummy
        };
        item.put(DataElement::new(TAG_TEXT_VALUE, vr, replacement));
        report.record(TAG_TEXT_VALUE, depth, effective, before_len, after_len);
    }

    /// A non-empty value valid for `vr`. `current` is the value being replaced,
    /// which the `UI` case needs so the dummy stays consistent with every other
    /// reference to the same UID.
    fn dummy_value(&self, vr: VR, current: &str) -> DicomValue<InMemDicomObject, InMemFragment> {
        let text = |s: &str| DicomValue::from(PrimitiveValue::from(s));
        match vr {
            VR::UI => {
                if current.trim().is_empty() {
                    zero_value(vr)
                } else {
                    text(&self.uids.map_uid(current.trim()))
                }
            }
            VR::DA => text("19000101"),
            VR::TM => text("000000"),
            VR::DT => text("19000101000000"),
            VR::AS => text("000Y"),
            VR::PN => text("ANONYMOUS"),
            VR::AE => text("ANONYMOUS"),
            // CS is uppercase letters, digits, space and underscore only.
            VR::CS => text("ANONYMIZED"),
            VR::LO | VR::SH | VR::ST | VR::LT | VR::UT | VR::UC => text("ANONYMIZED"),
            VR::UR => text("http://localhost/anonymized"),
            VR::IS | VR::DS => text("0"),
            VR::US | VR::OW => DicomValue::from(PrimitiveValue::from(0u16)),
            VR::SS => DicomValue::from(PrimitiveValue::from(0i16)),
            VR::UL => DicomValue::from(PrimitiveValue::from(0u32)),
            VR::SL => DicomValue::from(PrimitiveValue::from(0i32)),
            VR::UV => DicomValue::from(PrimitiveValue::from(0u64)),
            VR::SV => DicomValue::from(PrimitiveValue::from(0i64)),
            VR::FL => DicomValue::from(PrimitiveValue::from(0.0f32)),
            VR::FD => DicomValue::from(PrimitiveValue::from(0.0f64)),
            // SQ, AT and the binary VRs have no meaningful dummy; an empty
            // value is the closest honest answer and is reported as `Z`.
            _ => zero_value(vr),
        }
    }

    // ── Step 3b ───────────────────────────────────────────────────────────

    /// Strict only. Table E.1-1 names the attributes the standard knew could
    /// carry identity, and the dictionary has moved on since; TextValue
    /// (0040,A160) is not listed at all. So every `PN` the table does not list
    /// is emptied, and every free-text attribute (`LT`, `ST`, `UT`, `UC`) and
    /// every URL (`UR`, HIPAA Safe Harbor identifier N) it does not list is
    /// removed, at every depth.
    ///
    /// The short text VRs are left alone: too many technical attributes are
    /// `LO`, `SH` or `CS` to remove the unlisted ones without breaking objects.
    ///
    /// `content_item` is true for the items of a Content Sequence, whose
    /// TextValue the profile step has already replaced with a dummy: it is
    /// Type 1 in a TEXT item, so removing it would break the item.
    fn strip_unlisted_text(
        &self,
        ds: &mut InMemDicomObject,
        depth: u8,
        content_item: bool,
        report: &mut DeidReport,
    ) {
        if depth > MAX_SEQUENCE_DEPTH {
            report.refuse(TOO_DEEP);
            return;
        }
        let tags: Vec<Tag> = ds.iter().map(|e| e.header().tag).collect();
        for tag in tags {
            let Some(element) = ds.get(tag) else { continue };
            if matches!(element.value(), DicomValue::Sequence(_)) {
                let items_are_content = tag == TAG_CONTENT_SEQUENCE;
                ds.update_value(tag, |value| {
                    if let Some(items) = value.items_mut() {
                        for item in items.iter_mut() {
                            self.strip_unlisted_text(item, depth + 1, items_are_content, report);
                        }
                    }
                });
                continue;
            }
            if self.table.row(tag).is_some() || (content_item && tag == TAG_TEXT_VALUE) {
                continue;
            }
            let vr = element.header().vr();
            let before_len = value_len(element.value());
            match vr {
                VR::PN if before_len > 0 => {
                    ds.put(DataElement::new(tag, vr, PrimitiveValue::Empty));
                    report.record(tag, depth, Action::Zero, before_len, 0);
                }
                VR::LT | VR::ST | VR::UT | VR::UC | VR::UR => {
                    ds.remove_element(tag);
                    report.record(tag, depth, Action::Remove, before_len, 0);
                }
                _ => {}
            }
        }
    }

    // ── Step 4 ────────────────────────────────────────────────────────────

    /// Map every remaining `UI` value the exclusions allow.
    ///
    /// The profile table only names the UID attributes the standard knew about
    /// when it was written. This catches the rest: newer standard attributes
    /// when the table lags, and any UID attribute the table simply does not
    /// list. Private UIDs are already gone by now (step 2). Re-mapping a value
    /// step 3 already mapped is harmless — the map is idempotent.
    fn sweep_uids(&self, ds: &mut InMemDicomObject, depth: u8, report: &mut DeidReport) {
        if depth > MAX_SEQUENCE_DEPTH {
            report.refuse(TOO_DEEP);
            return;
        }
        let tags: Vec<Tag> = ds.iter().map(|e| e.header().tag).collect();
        for tag in tags {
            let Some(element) = ds.get(tag) else { continue };

            if matches!(element.value(), DicomValue::Sequence(_)) {
                ds.update_value(tag, |value| {
                    if let Some(items) = value.items_mut() {
                        for item in items.iter_mut() {
                            self.sweep_uids(item, depth + 1, report);
                        }
                    }
                });
                continue;
            }
            if element.header().vr() != VR::UI {
                continue;
            }
            let Ok(current) = element.value().to_str() else {
                continue;
            };
            let current = current.trim().to_owned();
            if !uids::is_mappable(tag, &current) {
                continue;
            }
            let mapped = self.uids.map_uid(&current);
            if mapped == current {
                continue;
            }
            let before_len = value_len(element.value());
            ds.put(DataElement::new(
                tag,
                VR::UI,
                DicomValue::from(PrimitiveValue::from(mapped.clone())),
            ));
            report.record(tag, depth, Action::NewUid, before_len, mapped.len());
        }
    }

    // ── Step 5 ────────────────────────────────────────────────────────────

    /// Shift every `DA` and `DT` value that survived the profile.
    ///
    /// `TM` is left alone: a time of day carries no longitudinal information by
    /// itself, and moving it would break acquisition ordering within a series
    /// for no privacy gain.
    fn shift_dates(
        &self,
        ds: &mut InMemDicomObject,
        days: i64,
        depth: u8,
        report: &mut DeidReport,
    ) {
        if depth > MAX_SEQUENCE_DEPTH {
            report.refuse(TOO_DEEP);
            return;
        }
        let tags: Vec<Tag> = ds.iter().map(|e| e.header().tag).collect();
        for tag in tags {
            let Some(element) = ds.get(tag) else { continue };
            let vr = element.header().vr();

            if matches!(element.value(), DicomValue::Sequence(_)) {
                ds.update_value(tag, |value| {
                    if let Some(items) = value.items_mut() {
                        for item in items.iter_mut() {
                            self.shift_dates(item, days, depth + 1, report);
                        }
                    }
                });
                continue;
            }
            if !matches!(vr, VR::DA | VR::DT) {
                continue;
            }
            let Ok(current) = element.value().to_str() else {
                continue;
            };
            let current = current.trim().to_owned();
            // `shift_value` returns `None` when nothing in the value parsed, so
            // an unreadable date is left exactly as it is rather than rewritten.
            let Some(shifted) = dates::shift_value(&current, days, vr == VR::DT) else {
                continue;
            };
            let before_len = value_len(element.value());
            let after_len = shifted.len();
            ds.put(DataElement::new(
                tag,
                vr,
                DicomValue::from(PrimitiveValue::from(shifted.clone())),
            ));
            self.record(
                report,
                tag,
                depth,
                Action::Shifted,
                (before_len, after_len),
                (&current, &shifted),
            );
        }
    }

    /// Record a change, with its values in Modify mode (plan-56 §1.4).
    fn record(
        &self,
        report: &mut DeidReport,
        tag: Tag,
        depth: u8,
        action: Action,
        lens: (usize, usize),
        values: (&str, &str),
    ) {
        if self.mode == JobMode::Modify {
            report.record_values(tag, depth, action, values.0.to_owned(), values.1.to_owned());
        } else {
            report.record(tag, depth, action, lens.0, lens.1);
        }
    }

    // ── Step 6 ────────────────────────────────────────────────────────────

    /// The replacement identity. Runs after the profile so it always wins.
    fn apply_identity(
        &self,
        obj: &mut DefaultDicomObject,
        snapshot: &Snapshot,
        report: &mut DeidReport,
    ) {
        self.replace_identity_value(
            obj,
            TAG_PATIENT_NAME,
            VR::PN,
            &self.config.patient_name,
            report,
        );
        self.replace_identity_value(obj, TAG_PATIENT_ID, VR::LO, &self.config.patient_id, report);
        let current_birth = string_at(obj, TAG_PATIENT_BIRTH_DATE);

        // The birth date participates in the job's shift like every other date,
        // so an age computed from it stays correct; the mode controls only how
        // much precision survives.
        let effective_birth = match self.dates {
            DatePolicy::Shift(days) => dates::shift_da(&snapshot.birth_date, days)
                .unwrap_or_else(|| snapshot.birth_date.clone()),
            _ => snapshot.birth_date.clone(),
        };
        let birth = match self.config.birth_date {
            BirthDateMode::Remove => String::new(),
            BirthDateMode::Keep => effective_birth,
            BirthDateMode::YearOnly => dates::year_only(&effective_birth).unwrap_or_default(),
        };
        // A birth date that already reads what it should is left alone: in
        // Modify mode with *Keep* nothing touched it, and rewriting it would
        // report a change that did not happen.
        let unchanged = self.mode == JobMode::Modify && birth == current_birth;
        if (!snapshot.birth_date.is_empty() || !birth.is_empty()) && !unchanged {
            let before_len = obj
                .element_opt(TAG_PATIENT_BIRTH_DATE)
                .ok()
                .flatten()
                .map(|e| value_len(e.value()))
                .unwrap_or(0);
            let action = if birth.is_empty() {
                Action::Zero
            } else {
                Action::Dummy
            };
            let after_len = birth.len();
            obj.put(DataElement::new(
                TAG_PATIENT_BIRTH_DATE,
                VR::DA,
                PrimitiveValue::from(birth.clone()),
            ));
            self.record(
                report,
                TAG_PATIENT_BIRTH_DATE,
                0,
                action,
                (before_len, after_len),
                (&current_birth, &birth),
            );
        }

        if self.config.other_ids {
            // The Basic Profile already zeroes these, so this is belt and
            // braces — but the checkbox promises the IDs are replaced, and that
            // promise should not quietly depend on the table continuing to say
            // `Z`. Nothing here can restore a value, only clear one.
            for (tag, vr) in [
                (TAG_ACCESSION_NUMBER, VR::SH),
                (TAG_STUDY_ID, VR::SH),
                (TAG_OTHER_PATIENT_IDS, VR::LO),
            ] {
                if let Some(element) = obj.element_opt(tag).ok().flatten() {
                    let before_len = value_len(element.value());
                    if before_len == 0 {
                        continue;
                    }
                    let before = string_at(obj, tag);
                    obj.put(DataElement::new(tag, vr, PrimitiveValue::Empty));
                    self.record(report, tag, 0, Action::Zero, (before_len, 0), (&before, ""));
                }
            }
            if obj
                .element_opt(TAG_OTHER_PATIENT_IDS_SEQ)
                .ok()
                .flatten()
                .is_some()
            {
                obj.remove_element(TAG_OTHER_PATIENT_IDS_SEQ);
                report.record(TAG_OTHER_PATIENT_IDS_SEQ, 0, Action::Remove, 0, 0);
            }
        }
    }

    fn replace_identity_value(
        &self,
        obj: &mut DefaultDicomObject,
        tag: Tag,
        vr: VR,
        mode: &ReplaceMode,
        report: &mut DeidReport,
    ) {
        let before_len = obj
            .element_opt(tag)
            .ok()
            .flatten()
            .map(|e| value_len(e.value()))
            .unwrap_or(0);
        let (value, action) = match mode {
            ReplaceMode::Keep => return,
            ReplaceMode::Remove => (String::new(), Action::Zero),
            ReplaceMode::Fixed(text) => (text.clone(), Action::Dummy),
        };
        let before = string_at(obj, tag);
        let after_len = value.len();
        obj.put(DataElement::new(
            tag,
            vr,
            PrimitiveValue::from(value.clone()),
        ));
        self.record(
            report,
            tag,
            0,
            action,
            (before_len, after_len),
            (&before, &value),
        );
    }

    // ── Step 7 ────────────────────────────────────────────────────────────

    /// Run the custom rules, in file order. They come last so a rule always
    /// wins over the profile.
    fn apply_rules(&self, obj: &mut DefaultDicomObject, report: &mut DeidReport) {
        for rule in &self.rules {
            let steps = rule.path.steps.clone();
            self.apply_rule_at(obj, rule, &steps, 0, report);
        }
    }

    fn apply_rule_at(
        &self,
        ds: &mut InMemDicomObject,
        rule: &Rule,
        steps: &[rules::PathStep],
        depth: u8,
        report: &mut DeidReport,
    ) {
        let Some((step, rest)) = steps.split_first() else {
            self.apply_rule_leaf(ds, rule, depth, report);
            return;
        };
        if depth > MAX_SEQUENCE_DEPTH {
            report.refuse(TOO_DEEP);
            return;
        }
        // Only these can create something: `?=` replaces what is there and a
        // delete removes it, so neither materializes a missing sequence.
        let creating = matches!(
            rule.action,
            rules::RuleAction::Assign(_) | rules::RuleAction::AddIfAbsent(_)
        );
        let label = rule.label();
        let name = tag_text(step.tag);

        if ds.get(step.tag).is_none() {
            // A missing intermediate sequence is materialized only for an
            // explicit `:1`. With no index or `:*` there are no items to walk,
            // and with `:n` (n > 1) there is no defined way to make n items.
            if creating && step.index == rules::Index::Item(1) {
                ds.put(DataElement::new(
                    step.tag,
                    VR::SQ,
                    DicomValue::Sequence(DataSetSequence::from(
                        vec![InMemDicomObject::new_empty()],
                    )),
                ));
            } else if creating {
                report.note(format!(
                    "{label}: sequence {name} is missing; only a step written `:1` \
                     creates one, so nothing was added"
                ));
                return;
            } else {
                return;
            }
        }

        let is_sequence = ds
            .get(step.tag)
            .is_some_and(|e| matches!(e.value(), DicomValue::Sequence(_)));
        if !is_sequence {
            report.note(format!(
                "{label}: {name} is not a sequence and cannot be descended into"
            ));
            return;
        }

        let item_count = ds
            .get(step.tag)
            .and_then(|e| e.value().items())
            .map(|items| items.len())
            .unwrap_or(0);
        match step.index {
            rules::Index::Item(n) if n > item_count => {
                report.note(format!(
                    "{label}: {name} has {item_count} item(s), so item {n} does not exist"
                ));
                return;
            }
            rules::Index::All if item_count == 0 => {
                report.note(format!("{label}: {name} has no items to walk"));
                return;
            }
            _ => {}
        }

        ds.update_value(step.tag, |value| {
            let Some(items) = value.items_mut() else {
                return;
            };
            match step.index {
                rules::Index::All => {
                    for item in items.iter_mut() {
                        self.apply_rule_at(item, rule, rest, depth + 1, report);
                    }
                }
                rules::Index::Item(n) => {
                    if let Some(item) = items.get_mut(n - 1) {
                        self.apply_rule_at(item, rule, rest, depth + 1, report);
                    }
                }
            }
        });
    }

    fn apply_rule_leaf(
        &self,
        ds: &mut InMemDicomObject,
        rule: &Rule,
        depth: u8,
        report: &mut DeidReport,
    ) {
        let tag = rule.path.leaf;
        let existing = ds.get(tag);
        let before_len = existing.map(|e| value_len(e.value())).unwrap_or(0);

        let current = existing
            .and_then(|e| e.value().to_str().ok())
            .map(|s| s.into_owned())
            .unwrap_or_default();
        let value = match &rule.action {
            rules::RuleAction::Delete => {
                // Deleting an attribute that is not there is a successful no-op,
                // not something worth a note on every instance of a job.
                if existing.is_some() {
                    ds.remove_element(tag);
                    self.record(
                        report,
                        tag,
                        depth,
                        Action::Remove,
                        (before_len, 0),
                        (&current, ""),
                    );
                }
                return;
            }
            // `?=` only where the attribute is, `+=` only where it is not.
            rules::RuleAction::Replace(_) if existing.is_none() => return,
            rules::RuleAction::AddIfAbsent(_) if existing.is_some() => return,
            rules::RuleAction::Assign(value)
            | rules::RuleAction::Replace(value)
            | rules::RuleAction::AddIfAbsent(value) => value,
        };

        // A VR written in the rule wins; then the one the attribute already
        // has, which knows itself better than the dictionary does; the
        // dictionary only when the rule is creating the attribute.
        let vr = rule
            .path
            .vr
            .or_else(|| existing.map(|e| e.header().vr()))
            .or_else(|| dictionary_vr(tag));
        let Some(vr) = vr else {
            report.note(format!(
                "{}: no VR is known for {}, so it cannot be created; write it as \
                 {}[VR] (e.g. [LO])",
                rule.label(),
                tag_text(tag),
                tag_text(tag)
            ));
            return;
        };

        let expanded = rules::expand(value, &current, &self.macro_context(), &|uid| {
            self.uids.map_uid(uid)
        });
        let encoded = match encode_value(vr, &expanded) {
            Ok(encoded) => encoded,
            Err(why) => {
                report.note(format!("{}: {} — {why}", rule.label(), tag_text(tag)));
                return;
            }
        };
        let after_len = value_len(&encoded);
        let action = if after_len == 0 {
            Action::Zero
        } else {
            Action::Dummy
        };
        ds.put(DataElement::new(tag, vr, encoded));
        self.record(
            report,
            tag,
            depth,
            action,
            (before_len, after_len),
            (&current, &expanded),
        );
    }

    fn macro_context(&self) -> rules::MacroContext<'_> {
        rules::MacroContext {
            today: &self.job_date,
            patient_name: replacement_text(&self.config.patient_name),
            patient_id: replacement_text(&self.config.patient_id),
        }
    }

    // ── Step 7b ───────────────────────────────────────────────────────────

    /// Strict only: refuse the object when one of the preset's checks fails.
    /// Every answer comes from the snapshot of the object as it arrived. The
    /// reasons name what failed, never a value.
    fn check_strict(&self, snapshot: &Snapshot, report: &mut DeidReport) {
        if let ReplaceMode::Fixed(id) = &self.config.patient_id
            && strict::pseudonym_conflict(id, &snapshot.patient_id)
        {
            report.refuse("the replacement Patient ID contains the original Patient ID");
        }
        if let Some(why) = &snapshot.burned_in_risk {
            report.refuse(why.clone());
        }
        if snapshot.encapsulated_document {
            report.refuse("an encapsulated document's content cannot be de-identified");
        }
        // The tab always hands Strict a defacing job; an engine built without
        // one cannot tell a frame without a face from one nobody looked at.
        if snapshot.defaceable && self.deface.is_none() {
            report.refuse("Strict requires a defacing job, and this run has none");
        }
        let masked = matches!(report.deface, DefaceOutcome::Masked { .. });
        let confirmed = self
            .deface
            .as_ref()
            .is_some_and(|job| job.confirmed_no_face(&snapshot.for_uid));
        match snapshot.face_risk {
            strict::FaceRisk::Yes if !masked => {
                report.refuse("the image may show the face and was not defaced");
            }
            // No BodyPartExamined: written unmasked only on the operator's
            // word, given in a viewer, that there is no face.
            strict::FaceRisk::Unknown if !masked && !confirmed => {
                report.refuse(
                    "the image has no Body Part Examined, was not defaced, and was not \
                     confirmed to show no face",
                );
            }
            _ => {}
        }
    }

    // ── Step 8 ────────────────────────────────────────────────────────────

    /// Stamp what was done. `(0400,0561)` Original Attributes Sequence is
    /// **removed, never written** — it would carry the original values straight
    /// back into the de-identified object.
    ///
    /// `deface` is what a defaced object may add (plan-57 §3.6): the `113102`
    /// code — only when the Basic Profile is claimed at all — a
    /// `(0012,0063)` component naming the shapes, and RecognizableVisualFeatures
    /// on an IOD that has it.
    fn stamp_provenance(&self, obj: &mut DefaultDicomObject, deface: Option<&deface::Claim>) {
        obj.remove_element(TAG_ORIGINAL_ATTRIBUTES_SEQ);
        if let Some(claim) = deface
            && claim.image_module
        {
            deface::stamp_visual_features(obj);
        }

        obj.put(DataElement::new(
            TAG_PATIENT_IDENTITY_REMOVED,
            VR::CS,
            PrimitiveValue::from(if self.config.claims_basic_profile() {
                "YES"
            } else {
                "NO"
            }),
        ));
        stamp_contributing_equipment(obj);
        self.stamp_temporal_information(obj);

        let mut codes = self.method_codes();
        if deface.is_some() && !codes.is_empty() {
            codes.push(deface::CODE_CLEAN_VISUAL);
        }

        // An empty code list means the settings do not implement the Basic
        // Profile (config::profile_deviations). Three things follow, and all
        // three are about not lying in the data:
        //
        //  * no code sequence — the option codes are options *of* the profile,
        //    so claiming them without it says nothing true. Any sequence the
        //    source already carried is removed, or a previous de-identifier's
        //    claim would stand for work this run did not do;
        //  * a plain-text method naming what was kept instead;
        //  * PatientIdentityRemoved = NO. The patient's name and id were
        //    replaced either way, but with every private attribute or the real
        //    birth date still in place this engine cannot assert that the
        //    identity is gone — and a consumer trusting a false YES is worse off
        //    than one that sees NO and looks.
        let mut summary: String = if codes.is_empty() {
            let mut parts = vec![
                "No PS3.15 confidentiality profile applied".to_owned(),
                "Patient identity replaced or removed".to_owned(),
            ];
            parts.extend(
                self.config
                    .profile_deviations()
                    .into_iter()
                    .map(str::to_owned),
            );
            parts.join("\\")
        } else {
            codes
                .iter()
                .map(|(_, meaning)| *meaning)
                .collect::<Vec<_>>()
                .join("\\")
        };
        if let Some(claim) = deface {
            summary.push('\\');
            summary.push_str(&claim.method_text());
        }
        obj.put(DataElement::new(
            TAG_DEIDENTIFICATION_METHOD,
            VR::LO,
            PrimitiveValue::from(summary),
        ));

        if codes.is_empty() {
            obj.remove_element(TAG_DEIDENTIFICATION_METHOD_CODE_SEQ);
            return;
        }

        let items: Vec<InMemDicomObject> = codes.iter().copied().map(dcm_code_item).collect();
        obj.put(DataElement::new(
            TAG_DEIDENTIFICATION_METHOD_CODE_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        ));
    }

    /// The CID 7050 codes for the options actually in effect. Public so the run
    /// report can state what the written objects themselves claim, rather than
    /// re-deriving it from the config and risking the two drifting apart.
    ///
    /// **Empty** when the settings deviate from the Basic Profile in a way no
    /// option covers ([`DeidConfig::profile_deviations`]). The option codes are
    /// options *of* the Basic Profile, so without it there is nothing truthful
    /// to claim.
    pub fn method_codes(&self) -> Vec<(&'static str, &'static str)> {
        if self.mode == JobMode::Modify || !self.config.claims_basic_profile() {
            return Vec::new();
        }
        let mut codes = vec![CODE_BASIC];
        if self.options.retain_longitudinal_full_dates {
            codes.push(CODE_RETAIN_FULL_DATES);
        }
        if self.options.retain_longitudinal_modified_dates {
            codes.push(CODE_RETAIN_MODIF_DATES);
        }
        if self.options.retain_patient_characteristics {
            codes.push(CODE_RETAIN_PAT_CHARS);
        }
        if self.options.retain_device_identity {
            codes.push(CODE_RETAIN_DEV_ID);
        }
        if self.options.retain_institution_identity {
            codes.push(CODE_RETAIN_INST_ID);
        }
        if self.options.retain_uids {
            codes.push(CODE_RETAIN_UIDS);
        }
        if matches!(self.config.private, PrivateMode::RetainSafe) {
            codes.push(CODE_RETAIN_SAFE_PRIVATE);
        }
        // `113105` Clean Descriptors is deliberately never claimed. The code
        // asserts that descriptors were *cleaned* — retained with a meaning but
        // without identifying information — and this engine does not clean, it
        // applies the stricter Basic Profile action. Stamping it because the
        // operator ticked the box would put a false conformance claim into the
        // object. See `DeidConfig::clean_descriptors`.
        codes
    }

    /// The codes a **defaced** object claims: [`Self::method_codes`] plus
    /// `113102`, or nothing when the profile itself is not claimed. Empty for
    /// a job without defacing.
    pub fn deface_method_codes(&self) -> Vec<(&'static str, &'static str)> {
        if self.deface.is_none() {
            return Vec::new();
        }
        let mut codes = self.method_codes();
        if !codes.is_empty() {
            codes.push(deface::CODE_CLEAN_VISUAL);
        }
        codes
    }

    /// `(0028,0303) LongitudinalTemporalInformationModified` from the resolved
    /// date policy. The attribute belongs to the General Image module, so it is
    /// only written on an object with pixel data; on any other object a value
    /// the source carried is removed rather than left to make a claim about
    /// dates this run handled differently.
    fn stamp_temporal_information(&self, obj: &mut DefaultDicomObject) {
        let has_pixels = [
            TAG_PIXEL_DATA,
            TAG_FLOAT_PIXEL_DATA,
            TAG_DOUBLE_FLOAT_PIXEL_DATA,
        ]
        .into_iter()
        .any(|tag| obj.get(tag).is_some());
        if !has_pixels {
            obj.remove_element(TAG_LONGITUDINAL_TEMPORAL_INFO_MODIFIED);
            return;
        }
        let value = match self.dates {
            DatePolicy::Profile => "REMOVED",
            DatePolicy::Shift(_) => "MODIFIED",
            DatePolicy::Keep => "UNMODIFIED",
        };
        obj.put(DataElement::new(
            TAG_LONGITUDINAL_TEMPORAL_INFO_MODIFIED,
            VR::CS,
            PrimitiveValue::from(value),
        ));
    }
}

/// Add this engine as an item of Contributing Equipment Sequence (0018,A001)
/// with Purpose of Reference `(109104, DCM, "De-identifying Equipment")`, as
/// PS3.15 E.1.1 proposes. Items already present — earlier contributors, or a
/// previous de-identification run — are kept and this one is appended.
///
/// No Contribution DateTime: under date shifting the real time of the run would
/// sit next to shifted study dates and bound the offset. No operator: the
/// operator's name would put a person's identity back into the object.
fn stamp_contributing_equipment(obj: &mut DefaultDicomObject) {
    let mut items: Vec<InMemDicomObject> = obj
        .get(TAG_CONTRIBUTING_EQUIPMENT_SEQ)
        .and_then(|e| e.items())
        .map(<[InMemDicomObject]>::to_vec)
        .unwrap_or_default();
    items.push(InMemDicomObject::from_element_iter(vec![
        DataElement::new(
            TAG_MANUFACTURER,
            VR::LO,
            PrimitiveValue::from(EQUIPMENT_MANUFACTURER),
        ),
        DataElement::new(
            TAG_MANUFACTURER_MODEL_NAME,
            VR::LO,
            PrimitiveValue::from(EQUIPMENT_MODEL_NAME),
        ),
        DataElement::new(
            TAG_SOFTWARE_VERSIONS,
            VR::LO,
            PrimitiveValue::from(env!("CARGO_PKG_VERSION")),
        ),
        DataElement::new(
            TAG_CONTRIBUTION_DESCRIPTION,
            VR::ST,
            PrimitiveValue::from("De-identification"),
        ),
        DataElement::new(
            TAG_PURPOSE_OF_REFERENCE_CODE_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(vec![dcm_code_item(
                CODE_DEIDENTIFYING_EQUIPMENT,
            )])),
        ),
    ]));
    obj.put(DataElement::new(
        TAG_CONTRIBUTING_EQUIPMENT_SEQ,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(items)),
    ));
}

/// A Code Sequence item with coding scheme `DCM`.
fn dcm_code_item((value, meaning): (&str, &str)) -> InMemDicomObject {
    InMemDicomObject::from_element_iter(vec![
        DataElement::new(TAG_CODE_VALUE, VR::SH, PrimitiveValue::from(value)),
        DataElement::new(
            TAG_CODING_SCHEME_DESIGNATOR,
            VR::SH,
            PrimitiveValue::from("DCM"),
        ),
        DataElement::new(TAG_CODE_MEANING, VR::LO, PrimitiveValue::from(meaning)),
    ])
}

// ---------------------------------------------------------------------------
// Step 9 — file meta
// ---------------------------------------------------------------------------

/// Point the file meta group at the de-identified object and drop the fields
/// that can carry site information.
fn update_file_meta(meta: &mut FileMetaTable, new_sop_uid: &str) {
    if !new_sop_uid.is_empty() {
        meta.media_storage_sop_instance_uid = new_sop_uid.to_owned();
    }
    meta.source_application_entity_title = None;
    meta.private_information_creator_uid = None;
    meta.private_information = None;
    meta.update_information_group_length();
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn string_at(obj: &DefaultDicomObject, tag: Tag) -> String {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.value().to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// `(GGGG,EEEE)`, for messages.
fn tag_text(tag: Tag) -> String {
    format!("({:04X},{:04X})", tag.group(), tag.element())
}

/// The replacement identity a `${patient_name}` / `${patient_id}` macro yields.
/// With *Keep* there is no replacement, so the macro is empty — use
/// `${keep}` on the attribute itself to reuse its value.
fn replacement_text(mode: &ReplaceMode) -> &str {
    match mode {
        ReplaceMode::Remove | ReplaceMode::Keep => "",
        ReplaceMode::Fixed(text) => text,
    }
}

/// The job's rules: the change table first, then the rule text (plan-56
/// §1.3). Errors of both, the table's named *change n*.
pub fn parse_job_rules(config: &DeidConfig) -> (Vec<Rule>, Vec<RuleError>) {
    let (mut rules, mut errors) = rules::parse_table_lines(&changes::compile(&config.changes));
    let (text_rules, text_errors) = rules::parse_all(&config.rules);
    rules.extend(text_rules);
    errors.extend(text_errors);
    (rules, errors)
}

/// The VR the standard dictionary gives `tag`, when it gives one unambiguously.
///
/// `VirtualVr::relaxed` is deliberately not used: it guesses `US` for `xs` and
/// `OW` for the `ox`/`px`/`lt` families, and writing a value under a guessed VR
/// is how an object becomes unreadable. A rule that names such an attribute is
/// refused with a note instead.
fn dictionary_vr(tag: Tag) -> Option<VR> {
    use dicom_core::dictionary::DataDictionary as _;
    dicom_dictionary_std::StandardDataDictionary
        .by_tag(tag)
        .and_then(|entry| entry.vr.exact())
}

/// Encode the text of a rule value for `vr`.
///
/// DICOM separates the components of a multi-valued attribute with `\`, and so
/// does the rule language, so numeric VRs are parsed component by component.
fn encode_value(vr: VR, text: &str) -> Result<DicomValue<InMemDicomObject, InMemFragment>, String> {
    use dicom_core::value::C;

    if text.is_empty() {
        return Ok(zero_value(vr));
    }
    let components = || text.split('\\');
    fn numeric<E: std::fmt::Display>(what: &'static str) -> impl Fn(E) -> String {
        move |e| format!("{e}: {what} expects numbers separated by `\\`")
    }

    Ok(match vr {
        // Text VRs take the value as written.
        VR::AE
        | VR::AS
        | VR::CS
        | VR::DA
        | VR::DS
        | VR::DT
        | VR::IS
        | VR::LO
        | VR::LT
        | VR::PN
        | VR::SH
        | VR::ST
        | VR::TM
        | VR::UC
        | VR::UI
        | VR::UR
        | VR::UT => DicomValue::from(PrimitiveValue::from(text.to_owned())),

        VR::US => {
            let v: Result<C<u16>, _> = components().map(|c| c.trim().parse()).collect();
            DicomValue::from(PrimitiveValue::U16(v.map_err(numeric("US"))?))
        }
        VR::SS => {
            let v: Result<C<i16>, _> = components().map(|c| c.trim().parse()).collect();
            DicomValue::from(PrimitiveValue::I16(v.map_err(numeric("SS"))?))
        }
        VR::UL => {
            let v: Result<C<u32>, _> = components().map(|c| c.trim().parse()).collect();
            DicomValue::from(PrimitiveValue::U32(v.map_err(numeric("UL"))?))
        }
        VR::SL => {
            let v: Result<C<i32>, _> = components().map(|c| c.trim().parse()).collect();
            DicomValue::from(PrimitiveValue::I32(v.map_err(numeric("SL"))?))
        }
        VR::UV => {
            let v: Result<C<u64>, _> = components().map(|c| c.trim().parse()).collect();
            DicomValue::from(PrimitiveValue::U64(v.map_err(numeric("UV"))?))
        }
        VR::SV => {
            let v: Result<C<i64>, _> = components().map(|c| c.trim().parse()).collect();
            DicomValue::from(PrimitiveValue::I64(v.map_err(numeric("SV"))?))
        }
        VR::FL => {
            let v: Result<C<f32>, _> = components().map(|c| c.trim().parse()).collect();
            DicomValue::from(PrimitiveValue::F32(v.map_err(|e| {
                format!("{e}: FL expects decimal numbers separated by `\\`")
            })?))
        }
        VR::FD => {
            let v: Result<C<f64>, _> = components().map(|c| c.trim().parse()).collect();
            DicomValue::from(PrimitiveValue::F64(v.map_err(|e| {
                format!("{e}: FD expects decimal numbers separated by `\\`")
            })?))
        }

        VR::SQ => {
            return Err(
                "is a sequence; a rule can delete it or descend into it with `->`, \
                 but cannot assign it a text value"
                    .to_owned(),
            );
        }
        other => {
            return Err(format!(
                "has VR {other}, which holds binary data a text rule cannot express"
            ));
        }
    })
}

/// A zero-length value of the right shape for `vr`.
fn zero_value(vr: VR) -> DicomValue<InMemDicomObject, InMemFragment> {
    if vr == VR::SQ {
        DicomValue::Sequence(DataSetSequence::from(Vec::<InMemDicomObject>::new()))
    } else {
        DicomValue::from(PrimitiveValue::Empty)
    }
}

/// Byte length for a primitive, item count for a sequence. Used only for the
/// report, which records lengths rather than values.
fn value_len(value: &DicomValue<InMemDicomObject, InMemFragment>) -> usize {
    match value {
        DicomValue::Primitive(p) => p.calculate_byte_len(),
        DicomValue::Sequence(seq) => seq.items().len(),
        DicomValue::PixelSequence(_) => 0,
    }
}

#[cfg(test)]
mod tests;
