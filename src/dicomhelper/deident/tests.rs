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
use dicom_dictionary_std::tags;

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
        str_el(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
        // Buried two sequence levels down; the table says X.
        str_el(tags::OTHER_PATIENT_NAMES, VR::PN, PHI_OTHER_NAMES),
        // A private block nested inside a sequence, with its creator.
        str_el(Tag(0x0029, 0x0010), VR::LO, "SIEMENS CSA HEADER"),
        str_el(Tag(0x0029, 0x1010), VR::LO, PHI_PRIVATE),
    ]);
    // (0008,1140) ReferencedImageSequence is marked X/Z/U* in Table E.1-1 —
    // the footnote means the UIDs *inside* it are replaced.
    let middle_item = InMemDicomObject::from_element_iter(vec![seq_el(
        tags::REFERENCED_IMAGE_SEQUENCE,
        vec![deep_item],
    )]);

    as_file(InMemDicomObject::from_element_iter(vec![
        str_el(tags::SOP_CLASS_UID, VR::UI, SOP_CT),
        str_el(tags::SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
        str_el(tags::STUDY_INSTANCE_UID, VR::UI, ORIGINAL_STUDY),
        str_el(tags::SERIES_INSTANCE_UID, VR::UI, ORIGINAL_SERIES),
        str_el(tags::STUDY_DATE, VR::DA, "20240115"),
        str_el(tags::STUDY_TIME, VR::TM, "101530"),
        str_el(tags::ACCESSION_NUMBER, VR::SH, PHI_ACCESSION),
        str_el(tags::INSTITUTION_NAME, VR::LO, PHI_INSTITUTION),
        str_el(tags::REFERRING_PHYSICIAN_NAME, VR::PN, PHI_PHYSICIAN),
        str_el(tags::STUDY_DESCRIPTION, VR::LO, PHI_STUDY_DESC),
        str_el(tags::PATIENT_NAME, VR::PN, PHI_NAME),
        str_el(tags::PATIENT_ID, VR::LO, PHI_ID),
        str_el(tags::PATIENT_BIRTH_DATE, VR::DA, PHI_BIRTH),
        str_el(tags::PATIENT_SEX, VR::CS, "M"),
        str_el(tags::PATIENT_AGE, VR::AS, "050Y"),
        str_el(tags::PATIENT_ADDRESS, VR::LO, PHI_ADDRESS),
        str_el(tags::PATIENT_TELEPHONE_NUMBERS, VR::SH, PHI_PHONE),
        str_el(tags::DEVICE_SERIAL_NUMBER, VR::LO, "SERIAL-12345"),
        // Must be removed, never written back.
        seq_el(
            tags::ORIGINAL_ATTRIBUTES_SEQUENCE,
            vec![InMemDicomObject::from_element_iter(vec![str_el(
                tags::PATIENT_NAME,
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
        seq_el(tags::REFERENCED_SERIES_SEQUENCE, vec![middle_item]),
        // Rows and Columns are not in the table either: an anonymizer must not
        // touch the parts of the object that make it an image.
        DataElement::new(tags::ROWS, VR::US, PrimitiveValue::from(64u16)),
        DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::from(64u16)),
    ]))
}

fn engine(config: DeidConfig) -> Deidentifier {
    let dates = DatePolicy::resolve(config.dates, Some("20240115"), "test-seed", "PAT1");
    Deidentifier::new(config, Arc::new(RetainUids), dates).expect("rules should parse")
}

/// An engine with the real consistent mapper, seeded for reproducibility.
fn engine_with_mapper(config: DeidConfig, mapper: Arc<UidMapper>) -> Deidentifier {
    let dates = DatePolicy::resolve(config.dates, Some("20240115"), "test-seed", "PAT1");
    Deidentifier::new(config, mapper, dates).expect("rules should parse")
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
        .element_opt(tags::REFERENCED_SERIES_SEQUENCE)
        .ok()
        .flatten()
        .expect("ReferencedSeriesSequence should survive");
    let outer_items = outer.value().items().expect("sequence");
    assert_eq!(outer_items.len(), 1);

    let middle = outer_items[0]
        .element_opt(tags::REFERENCED_IMAGE_SEQUENCE)
        .ok()
        .flatten()
        .expect("ReferencedImageSequence should survive `U*`");
    let inner_items = middle.value().items().expect("sequence");
    assert_eq!(inner_items.len(), 1);

    assert!(
        inner_items[0]
            .element_opt(tags::OTHER_PATIENT_NAMES)
            .ok()
            .flatten()
            .is_none(),
        "OtherPatientNames nested two levels down should be removed"
    );
    // The sibling UID inside the same item is still there (it is remapped by
    // the UID stage; `RetainUids` maps it to itself here).
    assert!(
        inner_items[0]
            .element_opt(tags::REFERENCED_SOP_INSTANCE_UID)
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
        tags::PATIENT_ADDRESS,           // PatientAddress
        tags::PATIENT_TELEPHONE_NUMBERS, // PatientTelephoneNumbers
        tags::STUDY_DESCRIPTION,         // StudyDescription
        tags::PATIENT_AGE,               // PatientAge (X without Retain Patient Chars.)
    ] {
        assert!(
            obj.element_opt(tag).ok().flatten().is_none(),
            "{tag} should have been removed"
        );
    }

    // Z — present but empty.
    for tag in [
        tags::ACCESSION_NUMBER,         // AccessionNumber
        tags::REFERRING_PHYSICIAN_NAME, // ReferringPhysicianName
        tags::PATIENT_BIRTH_DATE,       // PatientBirthDate (BirthDateMode::Remove)
        tags::STUDY_DATE,               // StudyDate
    ] {
        let value = text_at(&obj, tag)
            .unwrap_or_else(|| panic!("{tag} should still be present, zero length"));
        assert!(
            value.is_empty(),
            "{tag} should be zero length, got {value:?}"
        );
    }

    // D — present and non-empty.
    for tag in [
        tags::PATIENT_ID,           // PatientID       (Z/D)
        tags::INSTITUTION_NAME,     // InstitutionName (X/Z/D)
        tags::DEVICE_SERIAL_NUMBER, // DeviceSerialNumber (X/Z/D)
    ] {
        let value = text_at(&obj, tag).unwrap_or_else(|| panic!("{tag} should be present"));
        assert!(!value.is_empty(), "{tag} should carry a dummy value");
    }

    // The identity stage runs after the profile and wins: the default config
    // replaces rather than zeroes.
    assert_eq!(
        text_at(&obj, tags::PATIENT_NAME).as_deref(),
        Some("ANONYMOUS")
    );
    assert_eq!(text_at(&obj, tags::PATIENT_ID).as_deref(), Some("ANON001"));

    // Attributes the table does not list are untouched.
    assert_eq!(text_at(&obj, tags::ROWS).as_deref(), Some("64"));
    assert_eq!(text_at(&obj, tags::COLUMNS).as_deref(), Some("64"));
    assert_eq!(text_at(&obj, tags::SOP_CLASS_UID).as_deref(), Some(SOP_CT));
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

    assert_eq!(text_at(&obj, tags::PATIENT_SEX).as_deref(), Some("M"));
    assert_eq!(text_at(&obj, tags::PATIENT_AGE).as_deref(), Some("050Y"));
    // The identity itself is still replaced — characteristics are not identity.
    assert_eq!(
        text_at(&obj, tags::PATIENT_NAME).as_deref(),
        Some("ANONYMOUS")
    );
}

// ---------------------------------------------------------------------------
// Test 15 — provenance stamp
// ---------------------------------------------------------------------------

fn method_codes(obj: &DefaultDicomObject) -> Vec<String> {
    obj.element_opt(tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE)
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|items| items.to_vec()))
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            item.element_opt(tags::CODE_VALUE)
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

    assert_eq!(
        text_at(&obj, tags::PATIENT_IDENTITY_REMOVED).as_deref(),
        Some("YES")
    );

    // Original Attributes Sequence would carry the original values straight
    // back in — it must never be present.
    assert!(
        obj.element_opt(tags::ORIGINAL_ATTRIBUTES_SEQUENCE)
            .ok()
            .flatten()
            .is_none(),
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

    let method = text_at(&obj, tags::DEIDENTIFICATION_METHOD).expect("DeidentificationMethod");
    assert!(method.contains("Basic Application Confidentiality Profile"));
}

/// The `(code value, purpose code)` of each Contributing Equipment item.
fn contributing_equipment(obj: &DefaultDicomObject) -> Vec<(String, Vec<String>)> {
    let text = |item: &InMemDicomObject, tag| {
        item.element_opt(tag)
            .ok()
            .flatten()
            .and_then(|e| e.value().to_str().ok())
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    };
    obj.element_opt(tags::CONTRIBUTING_EQUIPMENT_SEQUENCE)
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|items| items.to_vec()))
        .unwrap_or_default()
        .iter()
        .map(|item| {
            let purposes = item
                .element_opt(tags::PURPOSE_OF_REFERENCE_CODE_SEQUENCE)
                .ok()
                .flatten()
                .and_then(|e| e.value().items())
                .unwrap_or_default()
                .iter()
                .map(|code| text(code, tags::CODE_VALUE))
                .collect();
            (text(item, tags::MANUFACTURER_MODEL_NAME), purposes)
        })
        .collect()
}

/// PS3.15 E.1.1: the de-identifying equipment is recorded in the Contributing
/// Equipment Sequence — appended, so earlier contributors and earlier runs stay.
#[test]
fn records_deidentifying_equipment() {
    let mut obj = phi_object();
    engine(DeidConfig::default()).apply(&mut obj);
    let ours = ("DICOM Browser".to_owned(), vec!["109104".to_owned()]);
    assert_eq!(contributing_equipment(&obj), vec![ours.clone()]);

    // Even settings that claim no profile still de-identified something.
    engine(DeidConfig::preset(Preset::Pseudonymize)).apply(&mut obj);
    assert_eq!(contributing_equipment(&obj), vec![ours.clone(), ours]);

    // Modify claims nothing, so it records nothing.
    let mut obj = phi_object();
    engine(DeidConfig::preset(Preset::Modify)).apply(&mut obj);
    assert!(contributing_equipment(&obj).is_empty());
}

/// Date attributes Table E.1-1 does not list — StudyUpdateDateTime (0008,041F),
/// ExpiryDate (0014,1020) — must not keep their real values when no temporal
/// option is in effect. With one they follow it like every other date.
#[test]
fn unlisted_dates_follow_the_date_policy() {
    let with_unlisted = || {
        let mut obj = phi_object();
        obj.put(str_el(
            tags::STUDY_UPDATE_DATE_TIME,
            VR::DT,
            "20240115101530",
        ));
        obj.put(seq_el(
            tags::REFERENCED_SERIES_SEQUENCE,
            vec![InMemDicomObject::from_element_iter(vec![str_el(
                tags::EXPIRY_DATE,
                VR::DA,
                "20240115",
            )])],
        ));
        obj
    };
    let nested_date = |obj: &DefaultDicomObject| {
        obj.get(tags::REFERENCED_SERIES_SEQUENCE)
            .and_then(|e| e.items())
            .and_then(|items| items.first())
            .and_then(|item| item.get(tags::EXPIRY_DATE))
            .and_then(|e| e.to_str().ok())
            .map(|s| s.trim().to_owned())
    };

    let mut obj = with_unlisted();
    engine(DeidConfig::default()).apply(&mut obj);
    assert_eq!(
        text_at(&obj, tags::STUDY_UPDATE_DATE_TIME).as_deref(),
        Some("19000101000000")
    );
    assert_eq!(nested_date(&obj).as_deref(), Some("19000101"));

    let mut obj = with_unlisted();
    engine(DeidConfig {
        dates: DateMode::Keep,
        ..Default::default()
    })
    .apply(&mut obj);
    assert_eq!(
        text_at(&obj, tags::STUDY_UPDATE_DATE_TIME).as_deref(),
        Some("20240115101530")
    );
    assert_eq!(nested_date(&obj).as_deref(), Some("20240115"));

    let mut obj = with_unlisted();
    engine(DeidConfig {
        dates: DateMode::ShiftFixed { days: -30 },
        ..Default::default()
    })
    .apply(&mut obj);
    assert_eq!(
        text_at(&obj, tags::STUDY_UPDATE_DATE_TIME).as_deref(),
        Some("20231216101530")
    );
    assert_eq!(nested_date(&obj).as_deref(), Some("20231216"));
}

/// (0028,0303) states what happened to the dates, on objects with pixel data
/// only, and a stale value from the source never survives.
#[test]
fn longitudinal_temporal_information_modified() {
    const TAG: Tag = tags::LONGITUDINAL_TEMPORAL_INFORMATION_MODIFIED;
    let image = || {
        let mut obj = phi_object();
        obj.put(DataElement::new(
            tags::PIXEL_DATA,
            VR::OB,
            PrimitiveValue::from(vec![0u8; 8]),
        ));
        obj.put(str_el(TAG, VR::CS, "UNMODIFIED"));
        obj
    };
    for (dates, expected) in [
        (DateMode::Remove, "REMOVED"),
        (DateMode::ShiftFixed { days: -30 }, "MODIFIED"),
        (DateMode::Keep, "UNMODIFIED"),
    ] {
        let mut obj = image();
        engine(DeidConfig {
            dates,
            ..Default::default()
        })
        .apply(&mut obj);
        assert_eq!(text_at(&obj, TAG).as_deref(), Some(expected), "{dates:?}");
    }

    // No pixel data, no General Image module: nothing is claimed.
    let mut obj = phi_object();
    obj.put(str_el(TAG, VR::CS, "UNMODIFIED"));
    engine(DeidConfig::default()).apply(&mut obj);
    assert!(obj.get(TAG).is_none());

    // Modify claims nothing about dates and leaves the attribute as read.
    let mut obj = image();
    engine(DeidConfig::preset(Preset::Modify)).apply(&mut obj);
    assert_eq!(text_at(&obj, TAG).as_deref(), Some("UNMODIFIED"));
}

/// Settings that keep every private attribute, or the real birth date, do not
/// implement the Basic Profile — and the objects must not say they do.
#[test]
fn unclaimable_settings_claim_nothing() {
    let mut obj = phi_object();
    engine(DeidConfig::preset(Preset::Pseudonymize)).apply(&mut obj);

    assert_eq!(
        text_at(&obj, tags::PATIENT_IDENTITY_REMOVED).as_deref(),
        Some("NO"),
        "identity cannot be asserted removed while private attributes stay"
    );
    assert!(
        obj.element_opt(tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE)
            .ok()
            .flatten()
            .is_none(),
        "no code sequence may be written when no profile is claimed"
    );

    // The free text has to say what actually happened instead.
    let method = text_at(&obj, tags::DEIDENTIFICATION_METHOD).expect("DeidentificationMethod");
    assert!(method.contains("No PS3.15 confidentiality profile applied"));
    assert!(method.contains("Private attributes retained"));
    assert!(method.contains("Patient birth date retained"));
    assert!(
        !method.contains("Basic Application Confidentiality Profile"),
        "the profile must not be named at all: {method}"
    );
}

/// Each deviation on its own is enough to void the claim.
#[test]
fn each_deviation_voids_the_claim() {
    let cases = [
        DeidConfig {
            private: PrivateMode::Retain,
            ..Default::default()
        },
        DeidConfig {
            birth_date: BirthDateMode::Keep,
            ..Default::default()
        },
    ];
    for config in cases {
        let mut obj = phi_object();
        engine(config).apply(&mut obj);
        assert!(method_codes(&obj).is_empty());
        assert_eq!(
            text_at(&obj, tags::PATIENT_IDENTITY_REMOVED).as_deref(),
            Some("NO")
        );
    }
}

/// A source object may already carry a previous de-identifier's claim. Leaving
/// it would let that claim stand for work this run did not do.
#[test]
fn stale_claim_is_removed_not_left_standing() {
    let mut obj = phi_object();
    // Stamp a full Basic-Profile claim first, then run settings that cannot
    // claim it, over the same object.
    engine(DeidConfig::default()).apply(&mut obj);
    assert!(
        !method_codes(&obj).is_empty(),
        "precondition: a claim exists"
    );

    engine(DeidConfig::preset(Preset::Pseudonymize)).apply(&mut obj);
    assert!(
        obj.element_opt(tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE)
            .ok()
            .flatten()
            .is_none(),
        "the earlier code sequence must not survive"
    );
    assert_eq!(
        text_at(&obj, tags::PATIENT_IDENTITY_REMOVED).as_deref(),
        Some("NO")
    );
}

/// Retain *options* are covered by CID 7050, so a run using them still
/// implements the profile and keeps saying so.
#[test]
fn covered_options_still_claim_the_profile() {
    let mut obj = phi_object();
    engine(DeidConfig::preset(Preset::Research)).apply(&mut obj);
    assert_eq!(
        text_at(&obj, tags::PATIENT_IDENTITY_REMOVED).as_deref(),
        Some("YES")
    );
    let codes = method_codes(&obj);
    assert!(codes.contains(&"113100".to_owned()));
    assert!(
        codes.contains(&"113108".to_owned()),
        "patient characteristics"
    );

    // Safe-private is a real option; retaining *everything* is not.
    let mut obj = phi_object();
    engine(DeidConfig {
        private: PrivateMode::RetainSafe,
        ..Default::default()
    })
    .apply(&mut obj);
    assert!(method_codes(&obj).contains(&"113111".to_owned()));
    assert_eq!(
        text_at(&obj, tags::PATIENT_IDENTITY_REMOVED).as_deref(),
        Some("YES")
    );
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

    for expected in [
        "113100", "113107", "113108", "113109", "113110", "113111", "113112",
    ] {
        assert!(codes.contains(&expected.to_owned()), "missing {expected}");
    }
    // Modified dates and full dates are mutually exclusive.
    assert!(!codes.contains(&"113106".to_owned()));

    // Every item carries the DCM scheme designator.
    let items = obj
        .element_opt(tags::DEIDENTIFICATION_METHOD_CODE_SEQUENCE)
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .unwrap_or_default();
    assert!(!items.is_empty());
    for item in &items {
        let scheme = item
            .element_opt(tags::CODING_SCHEME_DESIGNATOR)
            .ok()
            .flatten()
            .and_then(|e| e.value().to_str().ok())
            .map(|s| s.trim().to_owned());
        assert_eq!(scheme.as_deref(), Some("DCM"));
        assert!(
            item.element_opt(tags::CODE_MEANING)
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
        text_at(&obj, tags::SOP_INSTANCE_UID).as_deref(),
        Some(ORIGINAL_SOP)
    );
    assert_eq!(
        text_at(&obj, tags::STUDY_INSTANCE_UID).as_deref(),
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
    )
    .expect("rules should parse");
    let report = engine.apply(&mut obj);

    let new_sop = text_at(&obj, tags::SOP_INSTANCE_UID).expect("SOPInstanceUID");
    assert_ne!(new_sop, ORIGINAL_SOP, "the SOP Instance UID must change");
    assert_eq!(report.original_sop_uid, ORIGINAL_SOP);
    assert_eq!(report.new_sop_uid, new_sop);

    assert_eq!(
        obj.meta()
            .media_storage_sop_instance_uid
            .trim_end_matches('\0'),
        new_sop,
        "file meta must follow the data set"
    );
    assert_eq!(obj.meta().source_application_entity_title, None);
    assert_eq!(obj.meta().private_information, None);
    assert_eq!(obj.meta().private_information_creator_uid, None);
    // The SOP *Class* is not an instance identifier and must not be remapped.
    assert_eq!(
        obj.meta()
            .media_storage_sop_class_uid
            .trim_end_matches('\0'),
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
    assert_eq!(
        text_at(&reread, tags::PATIENT_IDENTITY_REMOVED).as_deref(),
        Some("YES")
    );
    assert_eq!(text_at(&reread, tags::ROWS).as_deref(), Some("64"));
    assert!(
        reread
            .element_opt(tags::ORIGINAL_ATTRIBUTES_SEQUENCE)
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
    // them to correlate), so they are not in this list; so is the identity
    // the object was written with, which the run report lists.
    assert_eq!(report.new_patient_name, "ANONYMOUS");
    let dump = format!(
        "{:?}",
        DeidReport {
            new_patient_name: String::new(),
            ..report.clone()
        }
    );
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
        .find(|c| c.tag == tags::PATIENT_ADDRESS)
        .expect("PatientAddress change");
    assert_eq!(address.action, Action::Remove);
    assert_eq!(address.before_len, PHI_ADDRESS.len());
    assert_eq!(address.after_len, 0);
    assert_eq!(address.depth, 0);

    // The nested removal is reported at its real depth.
    let nested = report
        .changes
        .iter()
        .find(|c| c.tag == tags::OTHER_PATIENT_NAMES)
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
        str_el(tags::REFERENCED_SOP_CLASS_UID, VR::UI, SOP_CT),
        str_el(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
    ]);
    as_file(InMemDicomObject::from_element_iter(vec![
        str_el(tags::SOP_CLASS_UID, VR::UI, SOP_CT),
        str_el(tags::SOP_INSTANCE_UID, VR::UI, "1.2.3.4.5.600.2"),
        str_el(tags::STUDY_INSTANCE_UID, VR::UI, ORIGINAL_STUDY),
        str_el(tags::SERIES_INSTANCE_UID, VR::UI, "1.2.3.4.5.501"),
        str_el(tags::FRAME_OF_REFERENCE_UID, VR::UI, "1.2.3.4.5.300"),
        seq_el(tags::REFERENCED_SERIES_SEQUENCE, vec![ref_item]),
    ]))
}

fn nested_ref_uid(obj: &DefaultDicomObject) -> String {
    let items = obj
        .element_opt(tags::REFERENCED_SERIES_SEQUENCE)
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .expect("ReferencedSeriesSequence");
    items[0]
        .element_opt(tags::REFERENCED_SOP_INSTANCE_UID)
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
    let new_sop = text_at(&image, tags::SOP_INSTANCE_UID).expect("SOPInstanceUID");
    assert_ne!(new_sop, ORIGINAL_SOP);
    assert_eq!(
        nested_ref_uid(&referencing),
        new_sop,
        "a nested ReferencedSOPInstanceUID must land on its target's new UID"
    );

    // The shared StudyInstanceUID maps identically in both.
    let study_a = text_at(&image, tags::STUDY_INSTANCE_UID).expect("study in image");
    let study_b = text_at(&referencing, tags::STUDY_INSTANCE_UID).expect("study in ref");
    assert_eq!(study_a, study_b);
    assert_ne!(study_a, ORIGINAL_STUDY);

    // Different originals stay different.
    let series_a = text_at(&image, tags::SERIES_INSTANCE_UID).unwrap();
    let series_b = text_at(&referencing, tags::SERIES_INSTANCE_UID).unwrap();
    assert_ne!(series_a, series_b);
}

const SOP_KOS: &str = "1.2.840.10008.5.1.4.1.1.88.59";

/// A Key Object Selection referencing [`phi_object`]'s image twice — from the
/// evidence sequence and from an IMAGE content item — with a TEXT item that
/// names the patient and a nested PNAME item.
fn kos_object() -> DefaultDicomObject {
    let sop_ref = || {
        InMemDicomObject::from_element_iter(vec![
            str_el(tags::REFERENCED_SOP_CLASS_UID, VR::UI, SOP_CT),
            str_el(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
        ])
    };
    let concept = |value: &str| {
        seq_el(
            tags::CONCEPT_NAME_CODE_SEQUENCE,
            vec![InMemDicomObject::from_element_iter(vec![
                str_el(tags::CODE_VALUE, VR::SH, value),
                str_el(tags::CODING_SCHEME_DESIGNATOR, VR::SH, "DCM"),
            ])],
        )
    };
    let pname_item = InMemDicomObject::from_element_iter(vec![
        str_el(tags::RELATIONSHIP_TYPE, VR::CS, "HAS OBS CONTEXT"),
        str_el(tags::VALUE_TYPE, VR::CS, "PNAME"),
        concept("121008"),
        str_el(tags::PERSON_NAME, VR::PN, PHI_PHYSICIAN),
    ]);
    let text_item = InMemDicomObject::from_element_iter(vec![
        str_el(tags::RELATIONSHIP_TYPE, VR::CS, "CONTAINS"),
        str_el(tags::VALUE_TYPE, VR::CS, "TEXT"),
        concept("113012"),
        str_el(tags::TEXT_VALUE, VR::UT, PHI_STUDY_DESC),
        seq_el(tags::CONTENT_SEQUENCE, vec![pname_item]),
    ]);
    let image_item = InMemDicomObject::from_element_iter(vec![
        str_el(tags::RELATIONSHIP_TYPE, VR::CS, "CONTAINS"),
        str_el(tags::VALUE_TYPE, VR::CS, "IMAGE"),
        seq_el(tags::REFERENCED_SOP_SEQUENCE, vec![sop_ref()]),
    ]);
    let evidence_series = InMemDicomObject::from_element_iter(vec![
        str_el(tags::SERIES_INSTANCE_UID, VR::UI, ORIGINAL_SERIES),
        seq_el(tags::REFERENCED_SOP_SEQUENCE, vec![sop_ref()]),
    ]);
    let evidence_study = InMemDicomObject::from_element_iter(vec![
        str_el(tags::STUDY_INSTANCE_UID, VR::UI, ORIGINAL_STUDY),
        seq_el(tags::REFERENCED_SERIES_SEQUENCE, vec![evidence_series]),
    ]);
    as_file(InMemDicomObject::from_element_iter(vec![
        str_el(tags::SOP_CLASS_UID, VR::UI, SOP_KOS),
        str_el(tags::SOP_INSTANCE_UID, VR::UI, "1.2.3.4.5.700"),
        str_el(tags::STUDY_INSTANCE_UID, VR::UI, ORIGINAL_STUDY),
        str_el(tags::SERIES_INSTANCE_UID, VR::UI, "1.2.3.4.5.502"),
        seq_el(
            tags::CURRENT_REQUESTED_PROCEDURE_EVIDENCE_SEQUENCE,
            vec![evidence_study],
        ),
        seq_el(tags::CONTENT_SEQUENCE, vec![text_item, image_item]),
    ]))
}

/// The items of the sequence at `tag` in `ds`.
fn items_at(ds: &InMemDicomObject, tag: Tag) -> Vec<InMemDicomObject> {
    ds.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .unwrap_or_else(|| panic!("sequence {tag} missing"))
}

fn item_text(ds: &InMemDicomObject, tag: Tag) -> Option<String> {
    ds.element_opt(tag)
        .ok()
        .flatten()
        .and_then(|e| e.value().to_str().ok())
        .map(|s| s.trim().to_owned())
}

/// Content Sequence is `D` in Table E.1-1. It must keep its content tree, with
/// the table applied inside, rather than be emptied: a KOS without its IMAGE
/// items references nothing.
#[test]
fn kos_content_tree_survives_with_mapped_references() {
    for strict in [false, true] {
        let mapper = Arc::new(UidMapper::new("job-seed"));
        let (config, deface) = if strict {
            let mut config = DeidConfig::preset(Preset::Strict);
            config.patient_id = ReplaceMode::Fixed("SUBJ-001".to_owned());
            (config, Some(DefaceJob::default()))
        } else {
            (DeidConfig::default(), None)
        };
        let mk = || {
            engine_with_mapper(config.clone(), Arc::clone(&mapper))
                .with_deface(deface.clone())
                .expect("engine")
        };

        let mut image = phi_object();
        mk().apply(&mut image);
        let mut kos = kos_object();
        let report = mk().apply(&mut kos);
        assert!(
            report.refused.is_none(),
            "strict={strict}: {:?}",
            report.refused
        );
        let new_sop = text_at(&image, tags::SOP_INSTANCE_UID).expect("SOPInstanceUID");

        let content = items_at(&kos, tags::CONTENT_SEQUENCE);
        assert_eq!(
            content.len(),
            2,
            "strict={strict}: content items were dropped"
        );

        // The IMAGE item's reference lands on the image's new UID.
        let image_ref = &items_at(&content[1], tags::REFERENCED_SOP_SEQUENCE)[0];
        assert_eq!(
            item_text(image_ref, tags::REFERENCED_SOP_INSTANCE_UID).as_deref(),
            Some(new_sop.as_str()),
            "strict={strict}"
        );
        assert_eq!(
            item_text(image_ref, tags::REFERENCED_SOP_CLASS_UID).as_deref(),
            Some(SOP_CT)
        );

        // …and so does the evidence sequence's.
        let study = &items_at(&kos, tags::CURRENT_REQUESTED_PROCEDURE_EVIDENCE_SEQUENCE)[0];
        let series = &items_at(study, tags::REFERENCED_SERIES_SEQUENCE)[0];
        let evidence_ref = &items_at(series, tags::REFERENCED_SOP_SEQUENCE)[0];
        assert_eq!(
            item_text(evidence_ref, tags::REFERENCED_SOP_INSTANCE_UID).as_deref(),
            Some(new_sop.as_str())
        );

        // TextValue is replaced, not removed: it is Type 1 in a TEXT item.
        assert_eq!(
            item_text(&content[0], tags::TEXT_VALUE).as_deref(),
            Some("ANONYMIZED"),
            "strict={strict}"
        );
        // The nested PNAME item keeps its place; the name does not survive.
        let pname = &items_at(&content[0], tags::CONTENT_SEQUENCE)[0];
        assert_eq!(
            item_text(pname, tags::PERSON_NAME).as_deref(),
            Some("ANONYMOUS")
        );

        let mut values = Vec::new();
        all_values(&kos, &mut values);
        for phi in [PHI_STUDY_DESC, PHI_PHYSICIAN, ORIGINAL_SOP, ORIGINAL_STUDY] {
            assert!(
                !values.iter().any(|v| v.contains(phi)),
                "strict={strict}: {phi} survived: {values:?}"
            );
        }
    }
}

/// Strict spares only a content item's own TextValue: one in another sequence
/// nested inside the item is not a content item's and is still removed.
#[test]
fn strict_keeps_text_value_only_in_content_items() {
    let text_value = tags::TEXT_VALUE;
    let mut obj = phi_object();
    obj.put(seq_el(
        tags::CONTENT_SEQUENCE,
        vec![InMemDicomObject::from_element_iter(vec![
            str_el(text_value, VR::UT, PHI_NAME),
            seq_el(
                tags::REFERENCED_SOP_SEQUENCE,
                vec![InMemDicomObject::from_element_iter(vec![str_el(
                    text_value,
                    VR::UT,
                    PHI_NAME,
                )])],
            ),
        ])],
    ));
    strict_engine("SUBJ-001").apply(&mut obj);
    let item = &items_at(&obj, tags::CONTENT_SEQUENCE)[0];
    assert_eq!(item_text(item, text_value).as_deref(), Some("ANONYMIZED"));
    let nested = &items_at(item, tags::REFERENCED_SOP_SEQUENCE)[0];
    assert!(nested.element_opt(text_value).ok().flatten().is_none());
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
    assert_eq!(text_at(&obj, tags::SOP_CLASS_UID).as_deref(), Some(SOP_CT));
    let items = obj
        .element_opt(tags::REFERENCED_SERIES_SEQUENCE)
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .unwrap();
    let ref_class = items[0]
        .element_opt(tags::REFERENCED_SOP_CLASS_UID)
        .ok()
        .flatten()
        .and_then(|e| e.value().to_str().ok())
        .map(|s| s.trim().to_owned());
    assert_eq!(ref_class.as_deref(), Some(SOP_CT));

    // Frame of Reference UID is remapped like every other instance UID.
    let frame = text_at(&obj, tags::FRAME_OF_REFERENCE_UID).expect("FrameOfReferenceUID");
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
        text_at(&obj, tags::FRAME_OF_REFERENCE_UID).as_deref(),
        Some("1.2.3.4.5.300")
    );
    assert_eq!(nested_ref_uid(&obj), ORIGINAL_SOP);
}

// ---------------------------------------------------------------------------
// Test 9 — date shifting
// ---------------------------------------------------------------------------

fn dated_object(study_date: &str) -> DefaultDicomObject {
    as_file(InMemDicomObject::from_element_iter(vec![
        str_el(tags::SOP_CLASS_UID, VR::UI, SOP_CT),
        str_el(tags::SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
        str_el(tags::STUDY_DATE, VR::DA, study_date),
        str_el(tags::STUDY_TIME, VR::TM, "101530.500"),
        str_el(
            tags::ACQUISITION_DATE_TIME,
            VR::DT,
            "20240115101530.123456+0100",
        ),
        // Not a date at all — must survive untouched rather than be corrupted.
        str_el(tags::ACQUISITION_DATE, VR::DA, "NOTADATE"),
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

    let a = text_at(&first, tags::STUDY_DATE).expect("StudyDate");
    let b = text_at(&second, tags::STUDY_DATE).expect("StudyDate");

    let da = dates::parse_da(&a).unwrap();
    let db = dates::parse_da(&b).unwrap();
    assert_eq!((db - da).num_days(), 30, "the 30-day gap must survive");
    assert_eq!((dates::parse_da("20240115").unwrap() - da).num_days(), 3650);

    // TM is never touched.
    assert_eq!(
        text_at(&first, tags::STUDY_TIME).as_deref(),
        Some("101530.500")
    );
    // DT keeps its time, fraction and offset; only the date moves.
    let dt = text_at(&first, tags::ACQUISITION_DATE_TIME).expect("AcquisitionDateTime");
    assert!(
        dt.ends_with("101530.123456+0100"),
        "the time half of a DT must survive: {dt}"
    );
    assert_eq!(&dt[..8], a.as_str());
    // An unparsable date survives verbatim.
    assert_eq!(
        text_at(&first, tags::ACQUISITION_DATE).as_deref(),
        Some("NOTADATE")
    );
}

/// The Basic Profile (no date option) still zeroes dates.
#[test]
fn remove_mode_zeroes_dates() {
    let mut obj = dated_object("20240115");
    engine(DeidConfig::default()).apply(&mut obj);
    assert_eq!(text_at(&obj, tags::STUDY_DATE).as_deref(), Some(""));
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
    Deidentifier::new(config, Arc::new(RetainUids), policy)
        .expect("rules should parse")
        .apply(&mut obj);
    assert_eq!(
        text_at(&obj, tags::STUDY_DATE).as_deref(),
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
    assert_eq!(text_at(&obj, tags::STUDY_DATE).as_deref(), Some("20240115"));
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
        text_at(&obj, tags::PATIENT_BIRTH_DATE).as_deref(),
        Some("19740101")
    );
}

#[test]
fn birth_date_modes() {
    // Remove — the default.
    let mut obj = phi_object();
    engine(DeidConfig::default()).apply(&mut obj);
    assert_eq!(text_at(&obj, tags::PATIENT_BIRTH_DATE).as_deref(), Some(""));

    // Keep restores the original, which the profile had already zeroed.
    let config = DeidConfig {
        birth_date: BirthDateMode::Keep,
        ..Default::default()
    };
    let mut obj = phi_object();
    engine(config).apply(&mut obj);
    assert_eq!(
        text_at(&obj, tags::PATIENT_BIRTH_DATE).as_deref(),
        Some(PHI_BIRTH)
    );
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

    let birth = text_at(&obj, tags::PATIENT_BIRTH_DATE).expect("PatientBirthDate");
    let study = text_at(&obj, tags::STUDY_DATE).expect("StudyDate");

    let age_before =
        (dates::parse_da("20240115").unwrap() - dates::parse_da(PHI_BIRTH).unwrap()).num_days();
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
        .element_opt(tags::REFERENCED_SERIES_SEQUENCE)
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .expect("outer sequence");
    let middle = outer[0]
        .element_opt(tags::REFERENCED_IMAGE_SEQUENCE)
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
        str_el(tags::SOP_CLASS_UID, VR::UI, SOP_CT),
        str_el(tags::SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
        // Listed in Table E.1-1 as `U` — profile stage *and* sweep.
        str_el(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
        // Not listed — sweep only.
        str_el(
            tags::MULTI_FRAME_SOURCE_SOP_INSTANCE_UID,
            VR::UI,
            ORIGINAL_SOP,
        ),
    ]));
    engine_with_mapper(DeidConfig::default(), Arc::clone(&mapper)).apply(&mut obj);

    let listed =
        text_at(&obj, tags::REFERENCED_SOP_INSTANCE_UID).expect("ReferencedSOPInstanceUID");
    let unlisted = text_at(&obj, tags::MULTI_FRAME_SOURCE_SOP_INSTANCE_UID)
        .expect("MultiFrameSourceSOPInstanceUID");
    let own = text_at(&obj, tags::SOP_INSTANCE_UID).expect("SOPInstanceUID");

    assert_eq!(
        listed, unlisted,
        "the same source UID diverged between the profile stage and the sweep"
    );
    assert_eq!(listed, own);
    assert_ne!(listed, ORIGINAL_SOP);

    // …and exactly one mapping was recorded for it, so the exported map does
    // not describe a chain of replacements.
    assert_eq!(
        mapper.len(),
        1,
        "expected one mapping, got {:?}",
        mapper.mappings()
    );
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
            text_at(&obj, tags::ACCESSION_NUMBER).as_deref(),
            Some(""),
            "AccessionNumber leaked with other_ids = {other_ids}"
        );
        assert!(!has(&obj, tags::OTHER_PATIENT_I_DS_SEQUENCE));
    }
}

// ---------------------------------------------------------------------------
// Tests 12–14 — custom rules
// ---------------------------------------------------------------------------

fn with_rules(rules: &[&str]) -> DeidConfig {
    DeidConfig {
        rules: rules.iter().map(|r| (*r).to_owned()).collect(),
        ..Default::default()
    }
}

/// Two levels of sequence, two items at each level, with a leaf Table E.1-1
/// does not list so the profile leaves it alone and only the rule moves it.
///
/// ```text
/// (0008,1115) item 1 -> (0008,1140) item 1 -> (0020,0013) = A1
///                                    item 2 -> (0020,0013) = A2
///             item 2 -> (0008,1140) item 1 -> (0020,0013) = B1
///                                    item 2 -> (0020,0013) = B2
/// ```
fn two_level_object() -> DefaultDicomObject {
    let leaf = |value: &str| {
        InMemDicomObject::from_element_iter(vec![str_el(tags::INSTANCE_NUMBER, VR::IS, value)])
    };
    let outer_item = |a: &str, b: &str| {
        InMemDicomObject::from_element_iter(vec![seq_el(
            tags::REFERENCED_IMAGE_SEQUENCE,
            vec![leaf(a), leaf(b)],
        )])
    };
    as_file(InMemDicomObject::from_element_iter(vec![
        str_el(tags::SOP_CLASS_UID, VR::UI, SOP_CT),
        str_el(tags::SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
        seq_el(
            tags::REFERENCED_SERIES_SEQUENCE,
            vec![outer_item("A1", "A2"), outer_item("B1", "B2")],
        ),
    ]))
}

/// The four leaf values, in `[outer][inner]` order.
fn two_level_values(obj: &DefaultDicomObject) -> Vec<String> {
    let outer = obj
        .element_opt(tags::REFERENCED_SERIES_SEQUENCE)
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .expect("outer sequence");
    let mut out = Vec::new();
    for outer_item in &outer {
        let inner = outer_item
            .element_opt(tags::REFERENCED_IMAGE_SEQUENCE)
            .ok()
            .flatten()
            .and_then(|e| e.value().items().map(|i| i.to_vec()))
            .expect("inner sequence");
        for inner_item in &inner {
            out.push(
                inner_item
                    .element_opt(tags::INSTANCE_NUMBER)
                    .ok()
                    .flatten()
                    .and_then(|e| e.value().to_str().ok())
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default(),
            );
        }
    }
    out
}

/// Test 12, applied: the two example paths of §6 reach *different* items. This
/// is what "`:n` binds to the step it is written on" means in practice.
#[test]
fn rule_index_binds_to_its_own_step() {
    // Every item of 1115, item 2 of 1140.
    let mut obj = two_level_object();
    engine(with_rules(&["(0008,1115)->(0008,1140):2->(0020,0013)=X"])).apply(&mut obj);
    assert_eq!(two_level_values(&obj), ["A1", "X", "B1", "X"]);

    // Item 2 of 1115, every item of 1140.
    let mut obj = two_level_object();
    engine(with_rules(&["(0008,1115):2->(0008,1140)->(0020,0013)=X"])).apply(&mut obj);
    assert_eq!(two_level_values(&obj), ["A1", "A2", "X", "X"]);

    // No index anywhere is the full cartesian walk.
    let mut obj = two_level_object();
    engine(with_rules(&["(0008,1115)->(0008,1140)->(0020,0013)=X"])).apply(&mut obj);
    assert_eq!(two_level_values(&obj), ["X", "X", "X", "X"]);

    // `:*` is the same as omitting the index.
    let mut obj = two_level_object();
    engine(with_rules(&["(0008,1115):*->(0008,1140):1->(0020,0013)=X"])).apply(&mut obj);
    assert_eq!(two_level_values(&obj), ["X", "A2", "X", "B2"]);
}

#[test]
fn rule_deletes_inside_a_sequence() {
    let mut obj = two_level_object();
    engine(with_rules(&["-(0008,1115):1->(0008,1140):2->(0020,0013)"])).apply(&mut obj);
    // The deleted leaf reads as absent; the others are untouched.
    assert_eq!(two_level_values(&obj), ["A1", "", "B1", "B2"]);
}

/// An item index past the end of a sequence is a reported no-op, not a panic.
#[test]
fn rule_out_of_range_index_is_reported() {
    let mut obj = two_level_object();
    let report = engine(with_rules(&["(0008,1115):5->(0020,0013)=X"])).apply(&mut obj);
    assert_eq!(two_level_values(&obj), ["A1", "A2", "B1", "B2"]);
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.contains("item 5 does not exist")),
        "expected a note, got {:?}",
        report.notes
    );
}

// ── Test 13 — precedence ──────────────────────────────────────────────────

/// A rule wins over both the profile action and the identity stage.
#[test]
fn rule_precedence() {
    let mut obj = phi_object();
    let report = engine(with_rules(&["(0010,0010)=SMITH^JANE"])).apply(&mut obj);

    // The profile says `Z` for PatientName and the identity stage sets
    // ANONYMOUS; the rule runs after both.
    assert_eq!(
        text_at(&obj, tags::PATIENT_NAME).as_deref(),
        Some("SMITH^JANE")
    );
    assert!(
        report.notes.is_empty(),
        "unexpected notes: {:?}",
        report.notes
    );

    // A delete rule beats the profile too: PatientID is `Z/D` → dummied, and
    // the identity stage sets ANON001, but the rule removes it outright.
    let mut obj = phi_object();
    engine(with_rules(&["-(0010,0020)"])).apply(&mut obj);
    assert!(!has(&obj, tags::PATIENT_ID));

    // Rules run in file order, so the last one to touch a tag wins.
    let mut obj = phi_object();
    engine(with_rules(&["(0010,0010)=FIRST", "(0010,0010)=SECOND"])).apply(&mut obj);
    assert_eq!(text_at(&obj, tags::PATIENT_NAME).as_deref(), Some("SECOND"));
}

/// An empty value sets a zero-length value; `-path` removes the attribute.
#[test]
fn rule_empty_value_is_not_a_delete() {
    let mut obj = phi_object();
    engine(with_rules(&["(0010,0020)="])).apply(&mut obj);
    assert_eq!(text_at(&obj, tags::PATIENT_ID).as_deref(), Some(""));
}

#[test]
fn rule_macros_expand_against_the_job() {
    let mapper = Arc::new(UidMapper::new("job-seed"));
    let config = with_rules(&[
        "(0008,1030)=study of ${patient_id}",
        "(0018,1000)=${today}",
        "(0020,0010)=${keep}",
    ]);
    let mut obj = phi_object();
    engine_with_mapper(config, Arc::clone(&mapper)).apply(&mut obj);

    assert_eq!(
        text_at(&obj, tags::STUDY_DESCRIPTION).as_deref(),
        Some("study of ANON001")
    );
    let today = chrono::Local::now().format("%Y%m%d").to_string();
    assert_eq!(
        text_at(&obj, tags::DEVICE_SERIAL_NUMBER).as_deref(),
        Some(&*today)
    );
    // `${keep}` leaves what the pipeline had already put there — StudyID is
    // zeroed by the profile, so it stays zero-length rather than reverting.
    assert_eq!(text_at(&obj, tags::STUDY_ID).as_deref(), Some(""));
}

/// `${uid}` routes through the job mapper, so a rule-assigned UID is consistent
/// with every other reference to the same source value.
#[test]
fn rule_uid_macro_uses_the_job_mapper() {
    let mapper = Arc::new(UidMapper::new("job-seed"));
    let config = with_rules(&["(0008,1155)=${uid}"]);
    let mut obj = as_file(InMemDicomObject::from_element_iter(vec![
        str_el(tags::SOP_CLASS_UID, VR::UI, SOP_CT),
        str_el(tags::SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
        str_el(tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, "1.2.3.4.5.900"),
    ]));
    engine_with_mapper(config, Arc::clone(&mapper)).apply(&mut obj);

    let assigned =
        text_at(&obj, tags::REFERENCED_SOP_INSTANCE_UID).expect("ReferencedSOPInstanceUID");
    assert!(assigned.starts_with("2.25."));
    // The rule sees the value the UID stage already produced, and mapping a
    // replacement again is a no-op, so it lands on that same value.
    assert_eq!(assigned, mapper.map_uid("1.2.3.4.5.900"));
}

// ── Test 14 — creation ────────────────────────────────────────────────────

#[test]
fn rule_creates_missing() {
    // A leaf that does not exist is created at the top level.
    let mut obj = phi_object();
    let report = engine(with_rules(&["(0008,103E)=SERIES LABEL"])).apply(&mut obj);
    assert_eq!(
        text_at(&obj, tags::SERIES_DESCRIPTION).as_deref(),
        Some("SERIES LABEL")
    );
    assert!(report.notes.is_empty(), "{:?}", report.notes);

    // A missing intermediate sequence is created — with one item — only for an
    // explicit `:1`.
    let mut obj = phi_object();
    let report = engine(with_rules(&["(0008,1110):1->(0020,0013)=7"])).apply(&mut obj);
    let items = obj
        .element_opt(tags::REFERENCED_STUDY_SEQUENCE)
        .ok()
        .flatten()
        .and_then(|e| e.value().items().map(|i| i.to_vec()))
        .expect("the sequence should have been created");
    assert_eq!(items.len(), 1, "exactly one item is materialized");
    assert_eq!(
        items[0]
            .element_opt(tags::INSTANCE_NUMBER)
            .ok()
            .flatten()
            .and_then(|e| e.value().to_str().ok())
            .map(|s| s.trim().to_owned())
            .as_deref(),
        Some("7")
    );
    assert!(report.notes.is_empty(), "{:?}", report.notes);

    // `:*` on a missing sequence has no items to walk: a reported no-op.
    for rule in [
        "(0008,1110):*->(0020,0013)=7",
        "(0008,1110)->(0020,0013)=7",
        "(0008,1110):2->(0020,0013)=7",
    ] {
        let mut obj = phi_object();
        let report = engine(with_rules(&[rule])).apply(&mut obj);
        assert!(
            !has(&obj, tags::REFERENCED_STUDY_SEQUENCE),
            "{rule} should not have created a sequence"
        );
        assert!(
            report
                .notes
                .iter()
                .any(|n| n.contains("(0008,1110)") && n.contains("missing")),
            "{rule} should have been reported, got {:?}",
            report.notes
        );
    }

    // A delete rule never creates anything, and says nothing about it.
    let mut obj = phi_object();
    let report = engine(with_rules(&["-(0008,1110):1->(0020,0013)"])).apply(&mut obj);
    assert!(!has(&obj, tags::REFERENCED_STUDY_SEQUENCE));
    assert!(report.notes.is_empty(), "{:?}", report.notes);
}

/// A rule that names an attribute whose VR cannot be known is refused, not
/// guessed at.
#[test]
fn rule_without_a_known_vr_is_reported() {
    let mut obj = phi_object();
    // A private data element: the standard dictionary cannot say what VR it
    // holds, and guessing is how an object becomes unreadable.
    let report = engine(with_rules(&["(0009,1055)=ACME"])).apply(&mut obj);
    assert!(!has(&obj, Tag(0x0009, 0x1055)));
    assert!(
        report.notes.iter().any(|n| n.contains("no VR is known")),
        "expected a note, got {:?}",
        report.notes
    );
}

/// A Private Creator, on the other hand, has a VR the dictionary does know, so
/// a rule can declare one. (The private-removal stage runs before rules, so a
/// block added this way survives.)
#[test]
fn rule_can_declare_a_private_creator() {
    let mut obj = phi_object();
    let report = engine(with_rules(&["(0009,0010)=ACME PRIVATE"])).apply(&mut obj);
    assert_eq!(
        text_at(&obj, Tag(0x0009, 0x0010)).as_deref(),
        Some("ACME PRIVATE")
    );
    assert!(report.notes.is_empty(), "{:?}", report.notes);
}

/// Descending into something that is not a sequence is reported, not forced.
#[test]
fn rule_through_a_non_sequence_is_reported() {
    let mut obj = phi_object();
    let report = engine(with_rules(&["(0010,0010):1->(0020,0013)=7"])).apply(&mut obj);
    assert!(
        report.notes.iter().any(|n| n.contains("is not a sequence")),
        "expected a note, got {:?}",
        report.notes
    );
}

/// A value that does not fit the attribute's VR is reported rather than written.
#[test]
fn rule_value_must_fit_the_vr() {
    let mut obj = phi_object();
    let report = engine(with_rules(&["(0028,0010)=not a number"])).apply(&mut obj);
    assert_eq!(text_at(&obj, tags::ROWS).as_deref(), Some("64"));
    assert!(
        report.notes.iter().any(|n| n.contains("(0028,0010)")),
        "expected a note, got {:?}",
        report.notes
    );

    // A sequence cannot be assigned a text value.
    let mut obj = phi_object();
    let report = engine(with_rules(&["(0008,1115)=x"])).apply(&mut obj);
    assert!(
        report.notes.iter().any(|n| n.contains("is a sequence")),
        "expected a note, got {:?}",
        report.notes
    );
}

/// An engine cannot be built at all while a rule does not parse: running a job
/// that silently ignored an operator's rule would be worse than not running.
#[test]
fn unparsable_rules_refuse_to_build_an_engine() {
    let config = with_rules(&["(0010,0010)=A", "rubbish", "(0010,0020):1=B"]);
    let dates = DatePolicy::resolve(config.dates, None, "seed", "PAT1");
    let errors = Deidentifier::new(config, Arc::new(RetainUids), dates)
        .err()
        .expect("an engine must not be built from unparsable rules");
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0].line, 2);
    assert_eq!(errors[1].line, 3);
}

// ---------------------------------------------------------------------------
// Modify mode (plan-56)
// ---------------------------------------------------------------------------

fn modify(changes: Vec<ChangeRow>, rules: &[&str]) -> DeidConfig {
    DeidConfig {
        changes,
        rules: rules.iter().map(|r| (*r).to_owned()).collect(),
        ..DeidConfig::preset(Preset::Modify)
    }
}

fn change(tag: &str, action: ChangeAction, value: &str) -> ChangeRow {
    ChangeRow {
        tag: tag.to_owned(),
        action,
        value: value.to_owned(),
        ..Default::default()
    }
}

/// Serialized bytes of a file object, meta included.
fn file_bytes(obj: &DefaultDicomObject) -> Vec<u8> {
    let mut out = Vec::new();
    obj.write_all(&mut out).expect("write");
    out
}

/// *Modify only* with nothing configured changes nothing at all: no profile,
/// no stamp, no meta rewrite — the written file is byte-identical.
#[test]
fn modify_with_nothing_configured_is_a_no_op() {
    let original = phi_object();
    let mut obj = phi_object();
    let report = engine(modify(vec![], &[])).apply(&mut obj);
    assert!(report.is_empty(), "{:?}", report.changes);
    assert_eq!(file_bytes(&obj), file_bytes(&original));
}

/// A rename touches the patient name and nothing else, and claims nothing.
#[test]
fn modify_renames_only_what_was_asked() {
    let mut config = modify(vec![], &[]);
    config.patient_name = ReplaceMode::Fixed("TEST^RENAMED".to_owned());
    let mut obj = phi_object();
    let report = engine(config).apply(&mut obj);

    assert_eq!(
        text_at(&obj, tags::PATIENT_NAME).as_deref(),
        Some("TEST^RENAMED")
    );
    // The profile would have removed all of these.
    assert_eq!(text_at(&obj, tags::PATIENT_ID).as_deref(), Some(PHI_ID));
    assert_eq!(
        text_at(&obj, tags::INSTITUTION_NAME).as_deref(),
        Some(PHI_INSTITUTION)
    );
    assert_eq!(
        text_at(&obj, tags::STUDY_DESCRIPTION).as_deref(),
        Some(PHI_STUDY_DESC)
    );
    assert_eq!(
        text_at(&obj, Tag(0x0019, 0x10FE)).as_deref(),
        Some(PHI_PRIVATE)
    );
    assert!(
        has(&obj, tags::ORIGINAL_ATTRIBUTES_SEQUENCE),
        "nothing removed for us"
    );
    // No provenance stamp, and the meta keeps its site fields.
    assert!(!has(&obj, tags::PATIENT_IDENTITY_REMOVED));
    assert!(!has(&obj, tags::DEIDENTIFICATION_METHOD));
    assert!(obj.meta().source_application_entity_title.is_some());
    // Exactly one change, with its values.
    assert_eq!(report.changes.len(), 1);
    assert_eq!(
        report.changes[0].values,
        Some((PHI_NAME.to_owned(), "TEST^RENAMED".to_owned()))
    );
}

/// The change table: set, replace-if-present, add-if-absent, empty, delete.
#[test]
fn modify_change_table_actions() {
    let config = modify(
        vec![
            change("StudyDescription", ChangeAction::Set, "Fixed"),
            change(
                "SeriesDescription",
                ChangeAction::ReplaceIfPresent,
                "absent stays absent",
            ),
            change(
                "InstitutionName",
                ChangeAction::AddIfAbsent,
                "present stays",
            ),
            change(
                "ReferringPhysicianName",
                ChangeAction::AddIfAbsent,
                "not reached",
            ),
            change("AccessionNumber", ChangeAction::Empty, ""),
            change("DeviceSerialNumber", ChangeAction::Delete, ""),
            change("StationName", ChangeAction::AddIfAbsent, "NEW STATION"),
        ],
        &[],
    );
    let mut obj = phi_object();
    let report = engine(config).apply(&mut obj);
    assert!(report.notes.is_empty(), "{:?}", report.notes);

    assert_eq!(
        text_at(&obj, tags::STUDY_DESCRIPTION).as_deref(),
        Some("Fixed")
    );
    assert!(!has(&obj, tags::SERIES_DESCRIPTION), "?= creates nothing");
    assert_eq!(
        text_at(&obj, tags::INSTITUTION_NAME).as_deref(),
        Some(PHI_INSTITUTION)
    );
    assert_eq!(
        text_at(&obj, tags::REFERRING_PHYSICIAN_NAME).as_deref(),
        Some(PHI_PHYSICIAN)
    );
    assert_eq!(text_at(&obj, tags::ACCESSION_NUMBER).as_deref(), Some(""));
    assert!(!has(&obj, tags::DEVICE_SERIAL_NUMBER));
    assert_eq!(
        text_at(&obj, tags::STATION_NAME).as_deref(),
        Some("NEW STATION")
    );
}

/// `?=` changes only where the attribute exists — here inside a sequence, in
/// the one item that has it.
#[test]
fn replace_if_present_inside_a_sequence() {
    let mut obj = phi_object();
    engine(modify(
        vec![],
        &["(0008,1115)->(0008,1140)->(0010,1001)?=OTHER^NAME"],
    ))
    .apply(&mut obj);
    let deep = deep_item_of(&obj);
    assert_eq!(
        deep.get(tags::OTHER_PATIENT_NAMES)
            .and_then(|e| e.value().to_str().ok())
            .map(|s| s.trim().to_owned())
            .as_deref(),
        Some("OTHER^NAME")
    );
}

/// A private tag the dictionary cannot type is created with the VR the rule
/// names — what plan-33 had to refuse.
#[test]
fn explicit_vr_creates_a_private_tag() {
    let mut obj = phi_object();
    let report = engine(modify(vec![], &["(0009,1055)[LO]=ACME"])).apply(&mut obj);
    assert!(report.notes.is_empty(), "{:?}", report.notes);
    let element = obj.element(Tag(0x0009, 0x1055)).expect("created");
    assert_eq!(element.vr(), VR::LO);
    assert_eq!(text_at(&obj, Tag(0x0009, 0x1055)).as_deref(), Some("ACME"));
}

/// UID remapping in Modify mode: the file meta follows the new SOP UID, and
/// nothing else in the meta changes.
#[test]
fn modify_with_new_uids_moves_the_meta_with_the_sop_uid() {
    let mut config = modify(vec![], &[]);
    config.uids = UidMode::Remap {
        seed: Some("s".to_owned()),
    };
    let mut obj = phi_object();
    let report = engine_with_mapper(config, Arc::new(UidMapper::new("s"))).apply(&mut obj);
    let new_sop = text_at(&obj, tags::SOP_INSTANCE_UID).unwrap();
    assert_ne!(new_sop, ORIGINAL_SOP);
    assert_eq!(report.new_sop_uid, new_sop);
    assert_eq!(
        obj.meta()
            .media_storage_sop_instance_uid()
            .trim_end_matches('\0'),
        new_sop
    );
    assert!(obj.meta().source_application_entity_title.is_some());
    assert!(!has(&obj, tags::PATIENT_IDENTITY_REMOVED), "still no stamp");
}

/// The Modify report carries values; the de-identification one never does.
#[test]
fn only_the_modify_report_carries_values() {
    let mut config = modify(
        vec![change("StudyDescription", ChangeAction::Set, "X")],
        &[],
    );
    config.dates = DateMode::ShiftFixed { days: 1 };
    let mut obj = phi_object();
    let report = engine(config).apply(&mut obj);
    assert!(report.changes.iter().all(|c| c.values.is_some()));
    let mut run = RunReport::new("now".into(), "Modify only".into(), vec![]);
    run.mode = JobMode::Modify;
    run.add(&report);
    let md = run.to_markdown();
    assert!(md.contains("# Modification run report"));
    assert!(md.contains(PHI_STUDY_DESC), "{md}");
    assert!(
        md.contains("20240116"),
        "the shifted study date is quoted: {md}"
    );

    let mut obj = phi_object();
    let report = engine(DeidConfig::preset(Preset::Full)).apply(&mut obj);
    assert!(report.changes.iter().all(|c| c.values.is_none()));
}

/// Changing modes does not change de-identification: a saved profile without
/// a mode is a de-identification profile.
#[test]
fn profiles_saved_before_modes_are_deidentification() {
    let json = serde_json::to_string(&DeidConfig::preset(Preset::Research)).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let obj = value.as_object_mut().unwrap();
    obj.remove("mode");
    obj.remove("changes");
    let back: DeidConfig = serde_json::from_value(value).unwrap();
    assert_eq!(back.mode, JobMode::Deidentify);
    assert!(back.changes.is_empty());
}

/// The table runs before the rule text, so a rule can refine a row.
#[test]
fn rule_text_runs_after_the_table() {
    let config = modify(
        vec![change("StudyDescription", ChangeAction::Set, "from table")],
        &["(0008,1030)=from text"],
    );
    let mut obj = phi_object();
    engine(config).apply(&mut obj);
    assert_eq!(
        text_at(&obj, tags::STUDY_DESCRIPTION).as_deref(),
        Some("from text")
    );
}

// ---------------------------------------------------------------------------
// Strict preset
// ---------------------------------------------------------------------------

/// A Strict engine with an (empty) defacing job, as the tab always provides.
fn strict_engine(patient_id: &str) -> Deidentifier {
    let mut config = DeidConfig::preset(Preset::Strict);
    config.patient_id = ReplaceMode::Fixed(patient_id.to_owned());
    engine(config)
        .with_deface(Some(DefaceJob::default()))
        .expect("Strict defaces")
}

/// Strict retains nothing beyond the Basic Profile: sex goes with the other
/// characteristics, and the only code claimed is the profile's own.
#[test]
fn strict_claims_the_basic_profile_alone() {
    let mut obj = phi_object();
    strict_engine("SUBJ-001").apply(&mut obj);

    assert_eq!(text_at(&obj, tags::PATIENT_SEX).as_deref(), Some(""));
    assert!(obj.element_opt(tags::PATIENT_AGE).ok().flatten().is_none());
    assert_eq!(text_at(&obj, tags::PATIENT_BIRTH_DATE).as_deref(), Some(""));
    assert_eq!(text_at(&obj, tags::PATIENT_ID).as_deref(), Some("SUBJ-001"));
    // The fixture is not defaced (it has no plane geometry), so no 113102.
    assert_eq!(method_codes(&obj), vec!["113100".to_owned()]);
    assert_eq!(
        text_at(&obj, tags::PATIENT_IDENTITY_REMOVED).as_deref(),
        Some("YES")
    );
}

/// A pseudonym that still carries the original Patient ID is refused, so the
/// object is not written.
#[test]
fn strict_refuses_a_pseudonym_containing_the_original() {
    let mut obj = phi_object();
    let report = strict_engine(&format!("trial-{}", PHI_ID.to_lowercase())).apply(&mut obj);
    let why = report.refused.expect("refused");
    assert!(why.text.contains("contains the original"), "{why}");
    assert_eq!(
        why.kind,
        crate::dicomhelper::deident::RefusalKind::PseudonymConflict
    );
}

/// Names and free text the table does not list are gone under Strict, at any
/// depth, and kept by Full, which follows the table alone.
#[test]
fn strict_strips_unlisted_names_and_text() {
    // TextValue is not in Table E.1-1. (0018,9506) stands in for a PN
    // attribute newer than the table: the engine goes by the element's VR.
    // Retrieve URL is not listed either, and a URL can name the patient.
    let unlisted_pn = tags::CONTRIBUTING_SOURCES_SEQUENCE;
    let text_value = tags::TEXT_VALUE;
    let retrieve_url = tags::RETRIEVE_URL;
    let build = || {
        let mut obj = phi_object();
        obj.put(str_el(text_value, VR::UT, PHI_NAME));
        obj.put(str_el(
            retrieve_url,
            VR::UR,
            "https://pacs.example.org/studies/DOE^JOHN",
        ));
        obj.put(seq_el(
            tags::REFERENCED_SERIES_SEQUENCE,
            vec![InMemDicomObject::from_element_iter(vec![str_el(
                unlisted_pn,
                VR::PN,
                PHI_NAME,
            )])],
        ));
        obj
    };

    let mut strict = build();
    strict_engine("SUBJ-001").apply(&mut strict);
    let mut values = Vec::new();
    all_values(&strict, &mut values);
    assert!(
        !values.iter().any(|v| v.contains("DOE")),
        "a name survived Strict: {values:?}"
    );
    assert!(strict.element_opt(text_value).ok().flatten().is_none());
    assert!(strict.element_opt(retrieve_url).ok().flatten().is_none());

    let mut full = build();
    engine(DeidConfig::preset(Preset::Full)).apply(&mut full);
    assert_eq!(text_at(&full, text_value).as_deref(), Some(PHI_NAME));
    assert!(full.element_opt(retrieve_url).ok().flatten().is_some());
}

/// Burned In Annotation YES is refused; the object is not written.
#[test]
fn strict_refuses_burned_in_annotation() {
    let mut obj = phi_object();
    obj.put(str_el(tags::BURNED_IN_ANNOTATION, VR::CS, "YES"));
    obj.put(DataElement::new(
        tags::PIXEL_DATA,
        VR::OW,
        PrimitiveValue::U16(vec![0u16; 4].into()),
    ));
    let report = strict_engine("SUBJ-001").apply(&mut obj);
    assert_eq!(
        report.refused.as_ref().map(|r| (r.kind, r.text.as_str())),
        Some((
            crate::dicomhelper::deident::RefusalKind::BurnedIn,
            "Burned In Annotation is YES"
        ))
    );
}

/// Strict without a defacing job refuses anything defacing has a view on.
#[test]
fn strict_without_a_defacing_job_refuses_images() {
    let mut config = DeidConfig::preset(Preset::Strict);
    config.patient_id = ReplaceMode::Fixed("SUBJ-001".to_owned());
    let mut obj = phi_object();
    let report = engine(config).apply(&mut obj);
    let why = report.refused.expect("refused");
    assert!(why.text.contains("defacing job"), "{why}");
    assert_eq!(
        why.kind,
        crate::dicomhelper::deident::RefusalKind::NoDefacingJob
    );
}

/// Past the nesting limit, an object is refused in every mode: what lies
/// below was not processed.
#[test]
fn nesting_past_the_limit_is_refused() {
    let mut item =
        InMemDicomObject::from_element_iter(vec![str_el(tags::PATIENT_NAME, VR::PN, PHI_NAME)]);
    for _ in 0..40 {
        item = InMemDicomObject::from_element_iter(vec![seq_el(
            tags::REFERENCED_SERIES_SEQUENCE,
            vec![item],
        )]);
    }
    let mut obj = phi_object();
    obj.put(seq_el(tags::REFERENCED_SERIES_SEQUENCE, vec![item]));
    let report = engine(DeidConfig::preset(Preset::Full)).apply(&mut obj);
    let why = report.refused.expect("refused");
    assert!(why.text.contains("nested deeper"), "{why}");
    assert_eq!(why.kind, crate::dicomhelper::deident::RefusalKind::TooDeep);

    // An ordinary object is not.
    let mut plain = phi_object();
    assert!(
        engine(DeidConfig::preset(Preset::Full))
            .apply(&mut plain)
            .refused
            .is_none()
    );
}

/// An encapsulated document is refused: nothing reads the PDF, and the
/// profile would blank (0042,0011) and write a hollow object claiming to be
/// one — with BurnedInAnnotation and the original length still in place.
#[test]
fn strict_refuses_encapsulated_documents() {
    let pdf = b"%PDF-1.4\n(DOE^JOHN treatment summary)\n%%EOF\n".to_vec();
    let inner = InMemDicomObject::from_element_iter(vec![
        str_el(tags::SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.104.1"),
        str_el(tags::SOP_INSTANCE_UID, VR::UI, ORIGINAL_SOP),
        str_el(tags::MODALITY, VR::CS, "DOC"),
        str_el(tags::PATIENT_NAME, VR::PN, PHI_NAME),
        str_el(tags::PATIENT_ID, VR::LO, PHI_ID),
        str_el(tags::BURNED_IN_ANNOTATION, VR::CS, "NO"),
        str_el(
            tags::MIME_TYPE_OF_ENCAPSULATED_DOCUMENT,
            VR::LO,
            "application/pdf",
        ),
        DataElement::new(
            tags::ENCAPSULATED_DOCUMENT_LENGTH,
            VR::UL,
            PrimitiveValue::from(pdf.len() as u32),
        ),
        DataElement::new(
            tags::ENCAPSULATED_DOCUMENT,
            VR::OB,
            PrimitiveValue::from(pdf),
        ),
    ]);
    let mut obj = as_file(inner);
    let why = strict_engine("SUBJ-001")
        .apply(&mut obj)
        .refused
        .expect("refused");
    assert!(why.text.contains("encapsulated document"), "{why}");
    assert_eq!(
        why.kind,
        crate::dicomhelper::deident::RefusalKind::EncapsulatedDocument
    );

    // An ordinary image is not caught by it.
    let mut ct = phi_object();
    assert!(strict_engine("SUBJ-001").apply(&mut ct).refused.is_none());
}
