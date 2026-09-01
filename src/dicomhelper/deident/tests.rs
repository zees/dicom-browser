//! Engine tests — plan-33 §10 tests 5 and 15–18. Tests 1–4 pin the table
//! itself and live in [`super::profile`].
//!
//! Everything here is built in code: no fixture paths, so the suite stays
//! machine-independent.

use std::sync::Arc;

use dicom_core::value::DataSetSequence;
use dicom_core::value::Value as DicomValue;
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_object::mem::InMemDicomObject;
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder};

use super::*;

const SOP_CT: &str = "1.2.840.10008.5.1.4.1.1.2";
const TS_EXPLICIT_LE: &str = "1.2.840.10008.1.2.1";

// PHI values the fixture carries. The roundtrip and report tests assert that
// none of them survives where it must not.
const PHI_NAME: &str = "DOE^JOHN^^MR";
const PHI_ID: &str = "PAT-4711";
const PHI_BIRTH: &str = "19740312";
const PHI_ADDRESS: &str = "12 Elm Street, Springfield";
const PHI_PHONE: &str = "+1-555-0100";
const PHI_PHYSICIAN: &str = "HOUSE^GREGORY";
const PHI_INSTITUTION: &str = "St. Elsewhere Hospital";
const PHI_ACCESSION: &str = "ACC-99887";
const PHI_STUDY_DESC: &str = "MR BRAIN FOR MR DOE";
const PHI_OTHER_NAMES: &str = "DOE^JOHNNY";

const ORIGINAL_SOP: &str = "1.2.3.4.5.600.1";
const ORIGINAL_SERIES: &str = "1.2.3.4.5.500";
const ORIGINAL_STUDY: &str = "1.2.3.4.5.400";

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn str_el(tag: Tag, vr: VR, value: &str) -> DataElement<InMemDicomObject> {
    DataElement::new(tag, vr, PrimitiveValue::from(value))
}

fn seq_el(tag: Tag, items: Vec<InMemDicomObject>) -> DataElement<InMemDicomObject> {
    DataElement::new(
        tag,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(items)),
    )
}

fn as_file(inner: InMemDicomObject) -> DefaultDicomObject {
    let meta = FileMetaTableBuilder::new()
        .media_storage_sop_class_uid(SOP_CT)
        .media_storage_sop_instance_uid(ORIGINAL_SOP)
        .transfer_syntax(TS_EXPLICIT_LE)
        .source_application_entity_title("ORIGINAL_AE")
        .build()
        .expect("file meta");
    inner.with_exact_meta(meta)
}

/// A PHI-rich object: identity, contacts, institution, descriptors, UIDs,
/// dates, a nested sequence, and an Original Attributes Sequence that must not
/// survive.
fn phi_object() -> DefaultDicomObject {
    let deep_item = InMemDicomObject::from_element_iter(vec![
        str_el(Tag(0x0008, 0x1155), VR::UI, ORIGINAL_SOP),
        // Buried two sequence levels down; the table says X.
        str_el(Tag(0x0010, 0x1001), VR::PN, PHI_OTHER_NAMES),
    ]);
    // (0008,1140) ReferencedImageSequence is marked X/Z/U* in Table E.1-1 —
    // the footnote means the UIDs *inside* it are replaced.
    let middle_item =
        InMemDicomObject::from_element_iter(vec![seq_el(Tag(0x0008, 0x1140), vec![deep_item])]);

    as_file(InMemDicomObject::from_element_iter(vec![
        str_el(Tag(0x0008, 0x0016), VR::UI, SOP_CT),
        str_el(Tag(0x0008, 0x0018), VR::UI, ORIGINAL_SOP),
        str_el(Tag(0x0020, 0x000D), VR::UI, ORIGINAL_STUDY),
        str_el(Tag(0x0020, 0x000E), VR::UI, ORIGINAL_SERIES),
        str_el(Tag(0x0008, 0x0020), VR::DA, "20240115"),
        str_el(Tag(0x0008, 0x0030), VR::TM, "101530"),
        str_el(Tag(0x0008, 0x0050), VR::SH, PHI_ACCESSION),
        str_el(Tag(0x0008, 0x0080), VR::LO, PHI_INSTITUTION),
        str_el(Tag(0x0008, 0x0090), VR::PN, PHI_PHYSICIAN),
        str_el(Tag(0x0008, 0x1030), VR::LO, PHI_STUDY_DESC),
        str_el(Tag(0x0010, 0x0010), VR::PN, PHI_NAME),
        str_el(Tag(0x0010, 0x0020), VR::LO, PHI_ID),
        str_el(Tag(0x0010, 0x0030), VR::DA, PHI_BIRTH),
        str_el(Tag(0x0010, 0x0040), VR::CS, "M"),
        str_el(Tag(0x0010, 0x1010), VR::AS, "050Y"),
        str_el(Tag(0x0010, 0x1040), VR::LO, PHI_ADDRESS),
        str_el(Tag(0x0010, 0x2154), VR::SH, PHI_PHONE),
        str_el(Tag(0x0018, 0x1000), VR::LO, "SERIAL-12345"),
        // Must be removed, never written back.
        seq_el(
            Tag(0x0400, 0x0561),
            vec![InMemDicomObject::from_element_iter(vec![str_el(
                Tag(0x0010, 0x0010),
                VR::PN,
                PHI_NAME,
            )])],
        ),
        // Not listed in Table E.1-1 — survives as the outer wrapper.
        seq_el(Tag(0x0008, 0x1115), vec![middle_item]),
        // Rows and Columns are not in the table either: an anonymizer must not
        // touch the parts of the object that make it an image.
        DataElement::new(Tag(0x0028, 0x0010), VR::US, PrimitiveValue::from(64u16)),
        DataElement::new(Tag(0x0028, 0x0011), VR::US, PrimitiveValue::from(64u16)),
    ]))
}

fn engine(config: DeidConfig) -> Deidentifier {
    Deidentifier::new(config, Arc::new(RetainUids))
}

fn text_at(obj: &DefaultDicomObject, tag: Tag) -> Option<String> {
    obj.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.value().to_str().ok())
        .map(|s| s.trim().to_owned())
}

/// Every value in the object, at any depth, as text — for leak checks.
fn all_values(ds: &InMemDicomObject, out: &mut Vec<String>) {
    for element in ds.iter() {
        match element.value() {
            DicomValue::Sequence(seq) => {
                for item in seq.items() {
                    all_values(item, out);
                }
            }
            value => {
                if let Ok(s) = value.to_str() {
                    out.push(s.into_owned());
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Test 5 — nested recursion
// ---------------------------------------------------------------------------

/// An `X` attribute two sequence levels down is removed, and the sequences
/// around it survive.
#[test]
fn nested_recursion() {
    let mut obj = phi_object();
    engine(DeidConfig::default()).apply(&mut obj);

    let outer = obj
        .element_opt(Tag(0x0008, 0x1115))
        .ok()
        .flatten()
        .expect("ReferencedSeriesSequence should survive");
    let outer_items = outer.value().items().expect("sequence");
    assert_eq!(outer_items.len(), 1);

    let middle = outer_items[0]
        .element_opt(Tag(0x0008, 0x1140))
        .ok()
        .flatten()
        .expect("ReferencedImageSequence should survive `U*`");
    let inner_items = middle.value().items().expect("sequence");
    assert_eq!(inner_items.len(), 1);

    assert!(
        inner_items[0]
            .element_opt(Tag(0x0010, 0x1001))
            .ok()
            .flatten()
            .is_none(),
        "OtherPatientNames nested two levels down should be removed"
    );
    // The sibling UID inside the same item is still there (it is remapped by
    // the UID stage; `RetainUids` maps it to itself here).
    assert!(
        inner_items[0]
            .element_opt(Tag(0x0008, 0x1155))
            .ok()
            .flatten()
            .is_some(),
        "ReferencedSOPInstanceUID should survive as a `U`"
    );
}

/// Top-level actions: `X` removes, `Z` empties, `D` leaves something non-empty.
#[test]
fn top_level_actions() {
    let mut obj = phi_object();
    engine(DeidConfig::default()).apply(&mut obj);

    // X — gone entirely.
    for tag in [
        Tag(0x0010, 0x1040), // PatientAddress
        Tag(0x0010, 0x2154), // PatientTelephoneNumbers
        Tag(0x0008, 0x1030), // StudyDescription
        Tag(0x0010, 0x1010), // PatientAge (X without Retain Patient Chars.)
    ] {
        assert!(
            obj.element_opt(tag).ok().flatten().is_none(),
            "{tag} should have been removed"
        );
    }

    // Z — present but empty.
    for tag in [
        Tag(0x0010, 0x0010), // PatientName
        Tag(0x0008, 0x0050), // AccessionNumber
        Tag(0x0008, 0x0090), // ReferringPhysicianName
        Tag(0x0010, 0x0030), // PatientBirthDate
        Tag(0x0008, 0x0020), // StudyDate
    ] {
        let value = text_at(&obj, tag)
            .unwrap_or_else(|| panic!("{tag} should still be present, zero length"));
        assert!(value.is_empty(), "{tag} should be zero length, got {value:?}");
    }

    // D — present and non-empty.
    for tag in [
        Tag(0x0010, 0x0020), // PatientID       (Z/D)
        Tag(0x0008, 0x0080), // InstitutionName (X/Z/D)
        Tag(0x0018, 0x1000), // DeviceSerialNumber (X/Z/D)
    ] {
        let value = text_at(&obj, tag).unwrap_or_else(|| panic!("{tag} should be present"));
        assert!(!value.is_empty(), "{tag} should carry a dummy value");
    }

    // Attributes the table does not list are untouched.
    assert_eq!(text_at(&obj, Tag(0x0028, 0x0010)).as_deref(), Some("64"));
    assert_eq!(text_at(&obj, Tag(0x0028, 0x0011)).as_deref(), Some("64"));
    assert_eq!(text_at(&obj, Tag(0x0008, 0x0016)).as_deref(), Some(SOP_CT));
}

/// Retain Patient Characteristics keeps sex and age that the Basic Profile
/// would otherwise strip.
#[test]
fn retain_patient_characteristics_keeps_values() {
    let config = DeidConfig {
        retain_patient_characteristics: true,
        ..Default::default()
    };
    let mut obj = phi_object();
    engine(config).apply(&mut obj);

    assert_eq!(text_at(&obj, Tag(0x0010, 0x0040)).as_deref(), Some("M"));
    assert_eq!(text_at(&obj, Tag(0x0010, 0x1010)).as_deref(), Some("050Y"));
    // The identity itself is still removed.
    assert_eq!(text_at(&obj, Tag(0x0010, 0x0010)).as_deref(), Some(""));
}

// ---------------------------------------------------------------------------
// Test 15 — provenance stamp
// ---------------------------------------------------------------------------

fn method_codes(obj: &DefaultDicomObject) -> Vec<String> {
    obj.element_opt(Tag(0x0012, 0x0064))
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|items| items.to_vec()))
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            item.element_opt(Tag(0x0008, 0x0100))
                .ok()
                .flatten()
                .and_then(|e| e.value().to_str().ok())
                .map(|s| s.trim().to_owned())
        })
        .collect()
}

#[test]
fn provenance_stamp() {
    let mut obj = phi_object();
    engine(DeidConfig::default()).apply(&mut obj);

    assert_eq!(text_at(&obj, Tag(0x0012, 0x0062)).as_deref(), Some("YES"));

    // Original Attributes Sequence would carry the original values straight
    // back in — it must never be present.
    assert!(
        obj.element_opt(Tag(0x0400, 0x0561)).ok().flatten().is_none(),
        "Original Attributes Sequence must be removed"
    );

    let codes = method_codes(&obj);
    assert!(codes.contains(&"113100".to_owned()), "Basic Profile code");
    // With the Full preset no retain option is on.
    for retained in ["113106", "113107", "113108", "113109", "113110", "113111"] {
        assert!(
            !codes.contains(&retained.to_owned()),
            "{retained} should not be claimed by the Full preset"
        );
    }

    let method = text_at(&obj, Tag(0x0012, 0x0063)).expect("DeidentificationMethod");
    assert!(method.contains("Basic Application Confidentiality Profile"));
}

/// The Clean Descriptors code asserts that descriptors were cleaned rather than
/// removed. This engine does not clean, so it must never claim the option — not
/// even when the operator ticks the box.
#[test]
fn clean_descriptors_is_never_claimed() {
    for clean in [true, false] {
        let config = DeidConfig {
            clean_descriptors: clean,
            ..Default::default()
        };
        let mut obj = phi_object();
        engine(config).apply(&mut obj);
        assert!(
            !method_codes(&obj).contains(&"113105".to_owned()),
            "Clean Descriptors claimed with clean_descriptors = {clean}"
        );
    }
}

#[test]
fn provenance_codes_follow_the_options() {
    let config = DeidConfig {
        retain_patient_characteristics: true,
        retain_device_identity: true,
        retain_institution_identity: true,
        dates: DateMode::ShiftFixed { days: -30 },
        private: PrivateMode::RetainSafe,
        uids: UidMode::Retain,
        ..Default::default()
    };

    let mut obj = phi_object();
    engine(config).apply(&mut obj);
    let codes = method_codes(&obj);

    for expected in ["113100", "113107", "113108", "113109", "113110", "113111", "113112"] {
        assert!(codes.contains(&expected.to_owned()), "missing {expected}");
    }
    // Modified dates and full dates are mutually exclusive.
    assert!(!codes.contains(&"113106".to_owned()));

    // Every item carries the DCM scheme designator.
    let items = obj
        .element_opt(Tag(0x0012, 0x0064))
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .unwrap_or_default();
    assert!(!items.is_empty());
    for item in &items {
        let scheme = item
            .element_opt(Tag(0x0008, 0x0102))
            .ok()
            .flatten()
            .and_then(|e| e.value().to_str().ok())
            .map(|s| s.trim().to_owned());
        assert_eq!(scheme.as_deref(), Some("DCM"));
        assert!(
            item.element_opt(Tag(0x0008, 0x0104))
                .ok()
                .flatten()
                .is_some(),
            "code meaning is required"
        );
    }
}

#[test]
fn retain_uids_keeps_the_original_identity() {
    let config = DeidConfig {
        uids: UidMode::Retain,
        ..Default::default()
    };
    let mut obj = phi_object();
    engine(config).apply(&mut obj);

    assert_eq!(
        text_at(&obj, Tag(0x0008, 0x0018)).as_deref(),
        Some(ORIGINAL_SOP)
    );
    assert_eq!(
        text_at(&obj, Tag(0x0020, 0x000D)).as_deref(),
        Some(ORIGINAL_STUDY)
    );
}

// ---------------------------------------------------------------------------
// Test 16 — file meta
// ---------------------------------------------------------------------------

#[test]
fn meta_follows_sop_uid() {
    /// Stands in for phase 2's consistent mapper.
    struct PrefixMapper;
    impl UidSource for PrefixMapper {
        fn map_uid(&self, original: &str) -> String {
            format!("2.25.{}", original.replace('.', ""))
        }
    }

    let mut obj = phi_object();
    let engine = Deidentifier::new(DeidConfig::default(), Arc::new(PrefixMapper));
    let report = engine.apply(&mut obj);

    let new_sop = text_at(&obj, Tag(0x0008, 0x0018)).expect("SOPInstanceUID");
    assert_ne!(new_sop, ORIGINAL_SOP, "the SOP Instance UID must change");
    assert_eq!(report.original_sop_uid, ORIGINAL_SOP);
    assert_eq!(report.new_sop_uid, new_sop);

    assert_eq!(
        obj.meta().media_storage_sop_instance_uid.trim_end_matches('\0'),
        new_sop,
        "file meta must follow the data set"
    );
    assert_eq!(obj.meta().source_application_entity_title, None);
    assert_eq!(obj.meta().private_information, None);
    assert_eq!(obj.meta().private_information_creator_uid, None);
    // The SOP *Class* is not an instance identifier and must not be remapped.
    assert_eq!(
        obj.meta().media_storage_sop_class_uid.trim_end_matches('\0'),
        SOP_CT
    );
}

// ---------------------------------------------------------------------------
// Test 17 — roundtrip
// ---------------------------------------------------------------------------

#[test]
fn roundtrip() {
    let mut obj = phi_object();
    engine(DeidConfig::default()).apply(&mut obj);

    let mut bytes = Vec::new();
    obj.write_all(&mut bytes).expect("write");
    let reread = DefaultDicomObject::from_reader(&bytes[..]).expect("re-read");

    // Nothing was lost in the write/read cycle.
    let mut before = Vec::new();
    all_values(&obj, &mut before);
    let mut after = Vec::new();
    all_values(&reread, &mut after);
    assert_eq!(
        before.len(),
        after.len(),
        "element count changed across the roundtrip"
    );

    // No PHI survives anywhere, at any depth.
    let dump = after.join("\u{1}");
    for phi in [
        PHI_NAME,
        PHI_ID,
        PHI_BIRTH,
        PHI_ADDRESS,
        PHI_PHONE,
        PHI_PHYSICIAN,
        PHI_INSTITUTION,
        PHI_ACCESSION,
        PHI_STUDY_DESC,
        PHI_OTHER_NAMES,
    ] {
        assert!(!dump.contains(phi), "{phi:?} survived de-identification");
    }

    // The stamp survives too, and the image is still an image.
    assert_eq!(text_at(&reread, Tag(0x0012, 0x0062)).as_deref(), Some("YES"));
    assert_eq!(text_at(&reread, Tag(0x0028, 0x0010)).as_deref(), Some("64"));
    assert!(
        reread
            .element_opt(Tag(0x0400, 0x0561))
            .ok()
            .flatten()
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// Test 18 — the report carries no values
// ---------------------------------------------------------------------------

#[test]
fn report_has_no_values() {
    let mut obj = phi_object();
    let report = engine(DeidConfig::default()).apply(&mut obj);

    assert!(!report.is_empty(), "the fixture should produce changes");
    assert!(report.count(Action::Remove) > 0);
    assert!(report.count(Action::Zero) > 0);

    // The whole report, rendered — no attribute value may appear in it. The
    // two SOP Instance UIDs are the documented exception (the worker needs
    // them to correlate), so they are not in this list.
    let dump = format!("{report:?}");
    for phi in [
        PHI_NAME,
        PHI_ID,
        PHI_BIRTH,
        PHI_ADDRESS,
        PHI_PHONE,
        PHI_PHYSICIAN,
        PHI_INSTITUTION,
        PHI_ACCESSION,
        PHI_STUDY_DESC,
        PHI_OTHER_NAMES,
        "ANONYMIZED",
        "ANONYMOUS",
    ] {
        assert!(!dump.contains(phi), "the report leaked {phi:?}");
    }

    // Lengths, not values: a removed attribute reports its original length and
    // an empty result.
    let address = report
        .changes
        .iter()
        .find(|c| c.tag == Tag(0x0010, 0x1040))
        .expect("PatientAddress change");
    assert_eq!(address.action, Action::Remove);
    assert_eq!(address.before_len, PHI_ADDRESS.len());
    assert_eq!(address.after_len, 0);
    assert_eq!(address.depth, 0);

    // The nested removal is reported at its real depth.
    let nested = report
        .changes
        .iter()
        .find(|c| c.tag == Tag(0x0010, 0x1001))
        .expect("nested OtherPatientNames change");
    assert_eq!(nested.depth, 2);
    assert_eq!(nested.action, Action::Remove);
}
