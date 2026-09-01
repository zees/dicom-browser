//! DICOM de-identification engine (DICOM PS3.15 Annex E).
//!
//! [`Deidentifier`] turns one object into a de-identified copy. It is
//! configured once per job with a [`DeidConfig`] and a [`UidSource`] shared by
//! every instance of that job, then applied to each object in turn.
//!
//! # What this is not
//!
//! Pixel data is **not** cleaned: burned-in annotations survive. Structured
//! content is treated as ordinary attributes, not parsed for free-text PHI.
//! This is not a certified de-identifier — its output must be reviewed before
//! release.
//!
//! # Pipeline
//!
//! The order is the contract the tests pin (plan-33 §8). The steps this module
//! implements today are marked; the rest arrive with later phases and slot in
//! at the numbered positions.
//!
//! 1. Snapshot the original identity                    *(phase 2)*
//! 2. Private attributes                                *(phase 2)*
//! 3. **Profile actions** — walk depth-first, apply `X`/`Z`/`D`/`U`/`K`
//! 4. UID sweep                                         *(phase 2)*
//! 5. Dates                                             *(phase 2)*
//! 6. Identity overrides                                *(phase 2)*
//! 7. Custom rules                                      *(phase 3)*
//! 8. **Provenance stamp**
//! 9. **File meta**
//! 10. **Report**

pub mod config;
pub mod profile;
pub mod report;

use dicom_core::value::DataSetSequence;
use dicom_core::value::Value as DicomValue;
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::mem::{InMemDicomObject, InMemFragment};
use dicom_object::{DefaultDicomObject, FileMetaTable};

pub use config::{
    BirthDateMode, DateMode, DeidConfig, Preset, PrivateMode, ReplaceMode, UidMode,
};
pub use profile::{Action, ProfileOptions, ProfileTable};
pub use report::{DeidChange, DeidReport};

const TAG_SOP_INSTANCE_UID: Tag = Tag(0x0008, 0x0018);
const TAG_PATIENT_IDENTITY_REMOVED: Tag = Tag(0x0012, 0x0062);
const TAG_DEIDENTIFICATION_METHOD: Tag = Tag(0x0012, 0x0063);
const TAG_DEIDENTIFICATION_METHOD_CODE_SEQ: Tag = Tag(0x0012, 0x0064);
const TAG_ORIGINAL_ATTRIBUTES_SEQ: Tag = Tag(0x0400, 0x0561);
const TAG_CODE_VALUE: Tag = Tag(0x0008, 0x0100);
const TAG_CODING_SCHEME_DESIGNATOR: Tag = Tag(0x0008, 0x0102);
const TAG_CODE_MEANING: Tag = Tag(0x0008, 0x0104);

/// Guards against a pathologically nested dataset costing the worker its stack.
/// Real objects nest a handful of levels; anything past this is malformed.
const MAX_SEQUENCE_DEPTH: u8 = 32;

// ---------------------------------------------------------------------------
// UID source
// ---------------------------------------------------------------------------

/// Supplies the replacement UIDs for the `U` action.
///
/// A job shares one implementation across every instance (and, once retrieval
/// runs in parallel, across threads), which is what makes references survive:
/// an RTSTRUCT's `ReferencedSOPInstanceUID` and the image it points at map to
/// the same new value. The consistent mapper arrives with phase 2; until then
/// the engine runs with [`RetainUids`], which is also what `UidMode::Retain`
/// uses.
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

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

pub struct Deidentifier {
    config: DeidConfig,
    options: ProfileOptions,
    table: &'static ProfileTable,
    uids: std::sync::Arc<dyn UidSource>,
}

impl Deidentifier {
    pub fn new(config: DeidConfig, uids: std::sync::Arc<dyn UidSource>) -> Self {
        let options = config.profile_options();
        Self {
            config,
            options,
            table: ProfileTable::shipped(),
            uids,
        }
    }

    pub fn config(&self) -> &DeidConfig {
        &self.config
    }

    /// De-identify `obj` in place, returning what changed.
    pub fn apply(&self, obj: &mut DefaultDicomObject) -> DeidReport {
        let mut report = DeidReport {
            original_sop_uid: string_at(obj, TAG_SOP_INSTANCE_UID),
            ..Default::default()
        };

        // Step 3 — profile actions.
        self.apply_profile(obj, 0, &mut report);

        // Step 8 — provenance.
        self.stamp_provenance(obj);

        // Step 9 — file meta follows the (possibly new) SOP Instance UID.
        report.new_sop_uid = string_at(obj, TAG_SOP_INSTANCE_UID);
        update_file_meta(obj.meta_mut(), &report.new_sop_uid);

        report
    }

    // ── Step 3 ────────────────────────────────────────────────────────────

    /// Walk `ds` depth-first. Sequences are descended into **before** the
    /// parent's own action is considered, so an `X` on a sequence still removes
    /// the whole thing, and an action inside a sequence that survives is
    /// applied either way.
    fn apply_profile(&self, ds: &mut InMemDicomObject, depth: u8, report: &mut DeidReport) {
        if depth > MAX_SEQUENCE_DEPTH {
            log::warn!("de-identification stopped at nesting depth {depth}");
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

            let Some(action) = self.table.action(tag, &self.options) else {
                continue;
            };
            let Some(element) = ds.get(tag) else { continue };
            let before_len = value_len(element.value());

            match action {
                Action::Keep => continue,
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

    // ── Step 8 ────────────────────────────────────────────────────────────

    /// Stamp what was done. `(0400,0561)` Original Attributes Sequence is
    /// **removed, never written** — it would carry the original values straight
    /// back into the de-identified object.
    fn stamp_provenance(&self, obj: &mut DefaultDicomObject) {
        obj.remove_element(TAG_ORIGINAL_ATTRIBUTES_SEQ);

        obj.put(DataElement::new(
            TAG_PATIENT_IDENTITY_REMOVED,
            VR::CS,
            PrimitiveValue::from("YES"),
        ));

        let codes = self.method_codes();
        let summary = codes
            .iter()
            .map(|(_, meaning)| *meaning)
            .collect::<Vec<_>>()
            .join("\\");
        obj.put(DataElement::new(
            TAG_DEIDENTIFICATION_METHOD,
            VR::LO,
            PrimitiveValue::from(summary),
        ));

        let items: Vec<InMemDicomObject> = codes
            .iter()
            .map(|(value, meaning)| {
                InMemDicomObject::from_element_iter(vec![
                    DataElement::new(TAG_CODE_VALUE, VR::SH, PrimitiveValue::from(*value)),
                    DataElement::new(
                        TAG_CODING_SCHEME_DESIGNATOR,
                        VR::SH,
                        PrimitiveValue::from("DCM"),
                    ),
                    DataElement::new(TAG_CODE_MEANING, VR::LO, PrimitiveValue::from(*meaning)),
                ])
            })
            .collect();
        obj.put(DataElement::new(
            TAG_DEIDENTIFICATION_METHOD_CODE_SEQ,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        ));
    }

    /// The CID 7050 codes for the options actually in effect.
    fn method_codes(&self) -> Vec<(&'static str, &'static str)> {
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
