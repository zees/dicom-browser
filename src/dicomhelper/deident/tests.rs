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
const PHI_PRIVATE: &str = "DOE JOHN 1974-03-12";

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
        // A private block nested inside a sequence, with its creator.
        str_el(Tag(0x0029, 0x0010), VR::LO, "SIEMENS CSA HEADER"),
        str_el(Tag(0x0029, 0x1010), VR::LO, PHI_PRIVATE),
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
        // Private attributes. (0019,100C) is on the Table E.3.10-1 safe list
        // under this creator; (0019,10FE) is not, and the whole SIEMENS CSA
        // block is unlisted.
        str_el(Tag(0x0019, 0x0010), VR::LO, "SIEMENS MR HEADER"),
        str_el(Tag(0x0019, 0x100C), VR::IS, "1000"),
        str_el(Tag(0x0019, 0x10FE), VR::LO, PHI_PRIVATE),
        str_el(Tag(0x0029, 0x0010), VR::LO, "SIEMENS CSA HEADER"),
        str_el(Tag(0x0029, 0x1010), VR::LO, PHI_PRIVATE),
        // Not listed in Table E.1-1 — survives as the outer wrapper.
        seq_el(Tag(0x0008, 0x1115), vec![middle_item]),
        // Rows and Columns are not in the table either: an anonymizer must not
        // touch the parts of the object that make it an image.
        DataElement::new(Tag(0x0028, 0x0010), VR::US, PrimitiveValue::from(64u16)),
        DataElement::new(Tag(0x0028, 0x0011), VR::US, PrimitiveValue::from(64u16)),
    ]))
}

fn engine(config: DeidConfig) -> Deidentifier {
    let dates = DatePolicy::resolve(config.dates, Some("20240115"), "test-seed", "PAT1");
    Deidentifier::new(config, Arc::new(RetainUids), dates)
}

/// An engine with the real consistent mapper, seeded for reproducibility.
fn engine_with_mapper(config: DeidConfig, mapper: Arc<UidMapper>) -> Deidentifier {
    let dates = DatePolicy::resolve(config.dates, Some("20240115"), "test-seed", "PAT1");
    Deidentifier::new(config, mapper, dates)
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
        Tag(0x0008, 0x0050), // AccessionNumber
        Tag(0x0008, 0x0090), // ReferringPhysicianName
        Tag(0x0010, 0x0030), // PatientBirthDate (BirthDateMode::Remove)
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

    // The identity stage runs after the profile and wins: the default config
    // replaces rather than zeroes.
    assert_eq!(
        text_at(&obj, Tag(0x0010, 0x0010)).as_deref(),
        Some("ANONYMOUS")
    );
    assert_eq!(text_at(&obj, Tag(0x0010, 0x0020)).as_deref(), Some("ANON001"));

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
    // The identity itself is still replaced — characteristics are not identity.
    assert_eq!(
        text_at(&obj, Tag(0x0010, 0x0010)).as_deref(),
        Some("ANONYMOUS")
    );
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
    let engine = Deidentifier::new(
        DeidConfig::default(),
        Arc::new(PrefixMapper),
        DatePolicy::Profile,
    );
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
        PHI_PRIVATE,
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
        PHI_PRIVATE,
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

// ---------------------------------------------------------------------------
// Test 6 — consistent UID replacement
// ---------------------------------------------------------------------------

/// A second object in the same job, referencing the first one's SOP Instance
/// UID from inside a sequence (the RTSTRUCT / KOS / REG pattern).
fn referencing_object() -> DefaultDicomObject {
    let ref_item = InMemDicomObject::from_element_iter(vec![
        str_el(Tag(0x0008, 0x1150), VR::UI, SOP_CT),
        str_el(Tag(0x0008, 0x1155), VR::UI, ORIGINAL_SOP),
    ]);
    as_file(InMemDicomObject::from_element_iter(vec![
        str_el(Tag(0x0008, 0x0016), VR::UI, SOP_CT),
        str_el(Tag(0x0008, 0x0018), VR::UI, "1.2.3.4.5.600.2"),
        str_el(Tag(0x0020, 0x000D), VR::UI, ORIGINAL_STUDY),
        str_el(Tag(0x0020, 0x000E), VR::UI, "1.2.3.4.5.501"),
        str_el(Tag(0x0020, 0x0052), VR::UI, "1.2.3.4.5.300"),
        seq_el(Tag(0x0008, 0x1115), vec![ref_item]),
    ]))
}

fn nested_ref_uid(obj: &DefaultDicomObject) -> String {
    let items = obj
        .element_opt(Tag(0x0008, 0x1115))
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .expect("ReferencedSeriesSequence");
    items[0]
        .element_opt(Tag(0x0008, 0x1155))
        .ok()
        .flatten()
        .and_then(|e| e.value().to_str().ok())
        .map(|s| s.trim().to_owned())
        .expect("ReferencedSOPInstanceUID")
}

#[test]
fn uid_consistency() {
    let mapper = Arc::new(UidMapper::new("job-seed"));
    let config = DeidConfig::default();

    let mut image = phi_object();
    engine_with_mapper(config.clone(), Arc::clone(&mapper)).apply(&mut image);
    let mut referencing = referencing_object();
    engine_with_mapper(config, Arc::clone(&mapper)).apply(&mut referencing);

    // The reference follows its target across two separate objects.
    let new_sop = text_at(&image, Tag(0x0008, 0x0018)).expect("SOPInstanceUID");
    assert_ne!(new_sop, ORIGINAL_SOP);
    assert_eq!(
        nested_ref_uid(&referencing),
        new_sop,
        "a nested ReferencedSOPInstanceUID must land on its target's new UID"
    );

    // The shared StudyInstanceUID maps identically in both.
    let study_a = text_at(&image, Tag(0x0020, 0x000D)).expect("study in image");
    let study_b = text_at(&referencing, Tag(0x0020, 0x000D)).expect("study in ref");
    assert_eq!(study_a, study_b);
    assert_ne!(study_a, ORIGINAL_STUDY);

    // Different originals stay different.
    let series_a = text_at(&image, Tag(0x0020, 0x000E)).unwrap();
    let series_b = text_at(&referencing, Tag(0x0020, 0x000E)).unwrap();
    assert_ne!(series_a, series_b);
}

/// Test 7, at the engine level: the sweep must not touch the SOP Class UID or
/// any value under the DICOM root, but must catch a UID attribute that Table
/// E.1-1 does not list at all.
#[test]
fn uid_exclusions_in_the_sweep() {
    let mapper = Arc::new(UidMapper::new("job-seed"));
    let mut obj = referencing_object();
    engine_with_mapper(DeidConfig::default(), mapper).apply(&mut obj);

    // SOP Class UID and the referenced SOP Class UID inside the sequence.
    assert_eq!(text_at(&obj, Tag(0x0008, 0x0016)).as_deref(), Some(SOP_CT));
    let items = obj
        .element_opt(Tag(0x0008, 0x1115))
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .unwrap();
    let ref_class = items[0]
        .element_opt(Tag(0x0008, 0x1150))
        .ok()
        .flatten()
        .and_then(|e| e.value().to_str().ok())
        .map(|s| s.trim().to_owned());
    assert_eq!(ref_class.as_deref(), Some(SOP_CT));

    // Frame of Reference UID is remapped like every other instance UID.
    let frame = text_at(&obj, Tag(0x0020, 0x0052)).expect("FrameOfReferenceUID");
    assert_ne!(frame, "1.2.3.4.5.300");
    assert!(frame.starts_with("2.25."));
}

/// With Retain UIDs the sweep is skipped entirely.
#[test]
fn retain_uids_skips_the_sweep() {
    let config = DeidConfig {
        uids: UidMode::Retain,
        ..Default::default()
    };
    let mut obj = referencing_object();
    engine(config).apply(&mut obj);
    assert_eq!(
        text_at(&obj, Tag(0x0020, 0x0052)).as_deref(),
        Some("1.2.3.4.5.300")
    );
    assert_eq!(nested_ref_uid(&obj), ORIGINAL_SOP);
}

// ---------------------------------------------------------------------------
// Test 9 — date shifting
// ---------------------------------------------------------------------------

fn dated_object(study_date: &str) -> DefaultDicomObject {
    as_file(InMemDicomObject::from_element_iter(vec![
        str_el(Tag(0x0008, 0x0016), VR::UI, SOP_CT),
        str_el(Tag(0x0008, 0x0018), VR::UI, ORIGINAL_SOP),
        str_el(Tag(0x0008, 0x0020), VR::DA, study_date),
        str_el(Tag(0x0008, 0x0030), VR::TM, "101530.500"),
        str_el(Tag(0x0008, 0x002A), VR::DT, "20240115101530.123456+0100"),
        // Not a date at all — must survive untouched rather than be corrupted.
        str_el(Tag(0x0008, 0x0022), VR::DA, "NOTADATE"),
    ]))
}

#[test]
fn date_shift_keeps_deltas() {
    let config = DeidConfig {
        dates: DateMode::ShiftFixed { days: -3650 },
        ..Default::default()
    };

    let mut first = dated_object("20240115");
    let mut second = dated_object("20240214"); // 30 days later
    engine(config.clone()).apply(&mut first);
    engine(config).apply(&mut second);

    let a = text_at(&first, Tag(0x0008, 0x0020)).expect("StudyDate");
    let b = text_at(&second, Tag(0x0008, 0x0020)).expect("StudyDate");

    let da = dates::parse_da(&a).unwrap();
    let db = dates::parse_da(&b).unwrap();
    assert_eq!((db - da).num_days(), 30, "the 30-day gap must survive");
    assert_eq!((dates::parse_da("20240115").unwrap() - da).num_days(), 3650);

    // TM is never touched.
    assert_eq!(
        text_at(&first, Tag(0x0008, 0x0030)).as_deref(),
        Some("101530.500")
    );
    // DT keeps its time, fraction and offset; only the date moves.
    let dt = text_at(&first, Tag(0x0008, 0x002A)).expect("AcquisitionDateTime");
    assert!(
        dt.ends_with("101530.123456+0100"),
        "the time half of a DT must survive: {dt}"
    );
    assert_eq!(&dt[..8], a.as_str());
    // An unparsable date survives verbatim.
    assert_eq!(
        text_at(&first, Tag(0x0008, 0x0022)).as_deref(),
        Some("NOTADATE")
    );
}

/// The Basic Profile (no date option) still zeroes dates.
#[test]
fn remove_mode_zeroes_dates() {
    let mut obj = dated_object("20240115");
    engine(DeidConfig::default()).apply(&mut obj);
    assert_eq!(text_at(&obj, Tag(0x0008, 0x0020)).as_deref(), Some(""));
}

/// A `ShiftToAnchor` that cannot be resolved must fall back to removing dates,
/// never to keeping them: the profile option follows the *resolved* policy.
#[test]
fn unresolvable_anchor_does_not_retain_dates() {
    let config = DeidConfig {
        dates: DateMode::ShiftToAnchor {
            anchor: *b"20000101",
        },
        ..Default::default()
    };
    let policy = DatePolicy::resolve(config.dates, None, "seed", "PAT1");
    assert_eq!(policy, DatePolicy::Profile);

    let mut obj = dated_object("20240115");
    Deidentifier::new(config, Arc::new(RetainUids), policy).apply(&mut obj);
    assert_eq!(
        text_at(&obj, Tag(0x0008, 0x0020)).as_deref(),
        Some(""),
        "an unresolved anchor must not leave the original date in place"
    );
}

/// Retain Longitudinal Full Dates keeps them exactly.
#[test]
fn keep_mode_leaves_dates_alone() {
    let config = DeidConfig {
        dates: DateMode::Keep,
        ..Default::default()
    };
    let mut obj = dated_object("20240115");
    engine(config).apply(&mut obj);
    assert_eq!(
        text_at(&obj, Tag(0x0008, 0x0020)).as_deref(),
        Some("20240115")
    );
}

// ---------------------------------------------------------------------------
// Test 10 — birth date
// ---------------------------------------------------------------------------

#[test]
fn birth_date_year_only() {
    let config = DeidConfig {
        birth_date: BirthDateMode::YearOnly,
        ..Default::default()
    };
    let mut obj = phi_object();
    engine(config).apply(&mut obj);
    assert_eq!(
        text_at(&obj, Tag(0x0010, 0x0030)).as_deref(),
        Some("19740101")
    );
}

#[test]
fn birth_date_modes() {
    // Remove — the default.
    let mut obj = phi_object();
    engine(DeidConfig::default()).apply(&mut obj);
    assert_eq!(text_at(&obj, Tag(0x0010, 0x0030)).as_deref(), Some(""));

    // Keep restores the original, which the profile had already zeroed.
    let config = DeidConfig {
        birth_date: BirthDateMode::Keep,
        ..Default::default()
    };
    let mut obj = phi_object();
    engine(config).apply(&mut obj);
    assert_eq!(text_at(&obj, Tag(0x0010, 0x0030)).as_deref(), Some(PHI_BIRTH));
}

/// A kept birth date follows the job's shift, so an age computed from it and a
/// shifted study date stays correct.
#[test]
fn kept_birth_date_follows_the_shift() {
    let config = DeidConfig {
        birth_date: BirthDateMode::Keep,
        dates: DateMode::ShiftFixed { days: -3650 },
        ..Default::default()
    };
    let mut obj = phi_object();
    engine(config).apply(&mut obj);

    let birth = text_at(&obj, Tag(0x0010, 0x0030)).expect("PatientBirthDate");
    let study = text_at(&obj, Tag(0x0008, 0x0020)).expect("StudyDate");

    let age_before = (dates::parse_da("20240115").unwrap()
        - dates::parse_da(PHI_BIRTH).unwrap())
    .num_days();
    let age_after =
        (dates::parse_da(&study).unwrap() - dates::parse_da(&birth).unwrap()).num_days();
    assert_eq!(age_before, age_after, "the age must survive the shift");
    assert_ne!(birth, PHI_BIRTH, "the birth date must move with the job");
}

// ---------------------------------------------------------------------------
// Test 11 — private attributes
// ---------------------------------------------------------------------------

fn has(obj: &InMemDicomObject, tag: Tag) -> bool {
    obj.element_opt(tag).ok().flatten().is_some()
}

fn deep_item_of(obj: &DefaultDicomObject) -> InMemDicomObject {
    let outer = obj
        .element_opt(Tag(0x0008, 0x1115))
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .expect("outer sequence");
    let middle = outer[0]
        .element_opt(Tag(0x0008, 0x1140))
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .expect("middle sequence");
    middle[0].clone()
}

#[test]
fn private_removed() {
    let mut obj = phi_object();
    engine(DeidConfig::default()).apply(&mut obj);

    // Every private element and every Private Creator, gone.
    for tag in [
        Tag(0x0019, 0x0010),
        Tag(0x0019, 0x100C),
        Tag(0x0019, 0x10FE),
        Tag(0x0029, 0x0010),
        Tag(0x0029, 0x1010),
    ] {
        assert!(!has(&obj, tag), "{tag} should have been removed");
    }

    // Including the block nested two sequence levels down.
    let deep = deep_item_of(&obj);
    assert!(!has(&deep, Tag(0x0029, 0x0010)), "nested creator survived");
    assert!(!has(&deep, Tag(0x0029, 0x1010)), "nested private survived");
}

#[test]
fn retain_safe_private_keeps_a_listed_block() {
    let config = DeidConfig {
        private: PrivateMode::RetainSafe,
        ..Default::default()
    };
    let mut obj = phi_object();
    engine(config).apply(&mut obj);

    // (0019,100C) "B Value" is on Table E.3.10-1 under SIEMENS MR HEADER, so it
    // and its creator stay.
    assert_eq!(text_at(&obj, Tag(0x0019, 0x100C)).as_deref(), Some("1000"));
    assert_eq!(
        text_at(&obj, Tag(0x0019, 0x0010)).as_deref(),
        Some("SIEMENS MR HEADER")
    );
    // An unlisted offset in the same safe block still goes.
    assert!(!has(&obj, Tag(0x0019, 0x10FE)), "unlisted offset survived");
    // The whole unlisted block goes, creator included.
    assert!(!has(&obj, Tag(0x0029, 0x0010)));
    assert!(!has(&obj, Tag(0x0029, 0x1010)));
}

#[test]
fn retain_all_private_keeps_everything() {
    let config = DeidConfig {
        private: PrivateMode::Retain,
        ..Default::default()
    };
    let mut obj = phi_object();
    engine(config).apply(&mut obj);
    assert_eq!(
        text_at(&obj, Tag(0x0029, 0x1010)).as_deref(),
        Some(PHI_PRIVATE)
    );
}

/// A UID that the profile table lists as `U` is mapped by the profile stage and
/// then seen again by the sweep; one the table does not list is only seen by the
/// sweep. Both paths must produce the same value, or a reference that crosses
/// them silently stops resolving.
///
/// `(0008,1167)` MultiFrameSourceSOPInstanceUID is a real instance-UID
/// attribute that Table E.1-1 does not list, so this is not a hypothetical.
#[test]
fn uid_mapping_is_path_independent() {
    let mapper = Arc::new(UidMapper::new("job-seed"));
    let mut obj = as_file(InMemDicomObject::from_element_iter(vec![
        str_el(Tag(0x0008, 0x0016), VR::UI, SOP_CT),
        str_el(Tag(0x0008, 0x0018), VR::UI, ORIGINAL_SOP),
        // Listed in Table E.1-1 as `U` — profile stage *and* sweep.
        str_el(Tag(0x0008, 0x1155), VR::UI, ORIGINAL_SOP),
        // Not listed — sweep only.
        str_el(Tag(0x0008, 0x1167), VR::UI, ORIGINAL_SOP),
    ]));
    engine_with_mapper(DeidConfig::default(), Arc::clone(&mapper)).apply(&mut obj);

    let listed = text_at(&obj, Tag(0x0008, 0x1155)).expect("ReferencedSOPInstanceUID");
    let unlisted = text_at(&obj, Tag(0x0008, 0x1167)).expect("MultiFrameSourceSOPInstanceUID");
    let own = text_at(&obj, Tag(0x0008, 0x0018)).expect("SOPInstanceUID");

    assert_eq!(
        listed, unlisted,
        "the same source UID diverged between the profile stage and the sweep"
    );
    assert_eq!(listed, own);
    assert_ne!(listed, ORIGINAL_SOP);

    // …and exactly one mapping was recorded for it, so the exported map does
    // not describe a chain of replacements.
    assert_eq!(mapper.len(), 1, "expected one mapping, got {:?}", mapper.mappings());
    assert_eq!(mapper.mappings()[0].0, ORIGINAL_SOP);
}

/// Mapping a replacement again is a no-op rather than a second derivation.
#[test]
fn mapper_is_idempotent() {
    let mapper = UidMapper::new("seed");
    let once = mapper.map_uid("1.2.3.4");
    let twice = mapper.map_uid(&once);
    assert_eq!(once, twice);
    assert_eq!(mapper.len(), 1);
}

/// `other_ids` can only clear identifying values, never restore one. The Basic
/// Profile already zeroes these, so switching it off must not change that.
#[test]
fn other_ids_never_restores_a_value() {
    for other_ids in [true, false] {
        let config = DeidConfig {
            other_ids,
            ..Default::default()
        };
        let mut obj = phi_object();
        engine(config).apply(&mut obj);
        assert_eq!(
            text_at(&obj, Tag(0x0008, 0x0050)).as_deref(),
            Some(""),
            "AccessionNumber leaked with other_ids = {other_ids}"
        );
        assert!(!has(&obj, Tag(0x0010, 0x1002)));
    }
}
