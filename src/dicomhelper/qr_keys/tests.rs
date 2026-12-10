use super::*;
use dicom_core::header::Header;
use dicom_core::value::{DataSetSequence, PrimitiveValue};
use dicom_core::{DataElement, VR};
use dicom_object::InMemDicomObject;

const STUDY_UID: &str = "1.2.3.4";
const SERIES_UID: &str = "1.2.3.4.5";

fn tag_list(obj: &InMemDicomObject) -> Vec<Tag> {
    obj.iter().map(|e| e.tag()).collect()
}

/// `template`, with every parent-level unique key given a single value, as
/// the user (or the browser) fills them before sending.
fn filled(model: InfoModel, level: QrLevel, kind: TemplateKind) -> Option<InMemDicomObject> {
    let mut obj = template(model, level, kind, Some("ISO_IR 192"))?;
    for parent in level.parents(model) {
        let key = parent.unique_key(model).unwrap();
        let (vr, value) = match parent {
            QrLevel::Patient => (VR::LO, "PID-1"),
            QrLevel::Study => (VR::UI, STUDY_UID),
            QrLevel::Series => (VR::UI, SERIES_UID),
            QrLevel::Image => unreachable!(),
        };
        obj.put(DataElement::new(key, vr, value));
    }
    Some(obj)
}

fn kinds(obj: &InMemDicomObject, ctx: &LintContext) -> Vec<LintKind> {
    lint(ctx, obj).into_iter().map(|l| l.kind).collect()
}

fn study_root_ctx(level: QrLevel) -> LintContext {
    LintContext::new(InfoModel::StudyRoot, Some(level))
}

/// A filled STUDY-level Study Root identifier plus `extra`.
fn study_query_with(extra: Vec<DataElement<InMemDicomObject>>) -> InMemDicomObject {
    let mut obj = filled(InfoModel::StudyRoot, QrLevel::Study, TemplateKind::Minimal).unwrap();
    for e in extra {
        obj.put(e);
    }
    obj
}

fn lints_of(extra: Vec<DataElement<InMemDicomObject>>) -> Vec<LintKind> {
    kinds(&study_query_with(extra), &study_root_ctx(QrLevel::Study))
}

// ── Levels and models ──

#[test]
fn study_root_has_no_patient_level() {
    assert!(!QrLevel::Patient.valid_in(InfoModel::StudyRoot));
    assert!(QrLevel::Patient.valid_in(InfoModel::PatientRoot));
    assert_eq!(QrLevel::Patient.unique_key(InfoModel::StudyRoot), None);
    assert_eq!(
        QrLevel::Image
            .parents(InfoModel::StudyRoot)
            .collect::<Vec<_>>(),
        [QrLevel::Study, QrLevel::Series]
    );
    assert_eq!(QrLevel::from_code("SERIES "), Some(QrLevel::Series));
    assert_eq!(QrLevel::from_code("series"), None);
}

#[test]
fn patient_keys_sit_at_study_level_in_study_root() {
    assert_eq!(
        key_spec(InfoModel::PatientRoot, tags::PATIENT_ID),
        Some((QrLevel::Patient, KeyKind::Unique))
    );
    assert_eq!(
        key_spec(InfoModel::StudyRoot, tags::PATIENT_ID),
        Some((QrLevel::Study, KeyKind::Required))
    );
    assert_eq!(
        key_spec(InfoModel::StudyRoot, tags::SERIES_NUMBER),
        Some((QrLevel::Series, KeyKind::Required))
    );
}

#[test]
fn every_table_tag_is_listed_once() {
    let mut seen = std::collections::HashSet::new();
    for k in KEYS {
        assert!(seen.insert(k.tag), "{} listed twice", k.tag);
        assert!(!is_control_key(k.tag), "{} is also a control key", k.tag);
    }
}

// ── Templates ──

#[test]
fn minimal_templates_hold_level_and_unique_keys() {
    let t = template(
        InfoModel::StudyRoot,
        QrLevel::Series,
        TemplateKind::Minimal,
        None,
    )
    .unwrap();
    assert_eq!(
        tag_list(&t),
        [
            tags::QUERY_RETRIEVE_LEVEL,
            tags::STUDY_INSTANCE_UID,
            tags::SERIES_INSTANCE_UID
        ]
    );
    assert_eq!(
        t.get(tags::QUERY_RETRIEVE_LEVEL).unwrap().to_str().unwrap(),
        "SERIES"
    );
    assert_eq!(t.get(tags::STUDY_INSTANCE_UID).unwrap().vr(), VR::UI);

    let t = template(
        InfoModel::PatientRoot,
        QrLevel::Image,
        TemplateKind::Minimal,
        None,
    )
    .unwrap();
    assert_eq!(
        tag_list(&t),
        [
            tags::SOP_INSTANCE_UID,
            tags::QUERY_RETRIEVE_LEVEL,
            tags::PATIENT_ID,
            tags::STUDY_INSTANCE_UID,
            tags::SERIES_INSTANCE_UID
        ]
    );
}

#[test]
fn required_templates_add_the_levels_required_keys() {
    let t = template(
        InfoModel::StudyRoot,
        QrLevel::Study,
        TemplateKind::Required,
        None,
    )
    .unwrap();
    for tag in [
        tags::STUDY_DATE,
        tags::STUDY_TIME,
        tags::ACCESSION_NUMBER,
        tags::STUDY_ID,
        tags::PATIENT_NAME,
        tags::PATIENT_ID,
    ] {
        assert!(t.get(tag).is_some(), "{tag} missing");
    }
    // Patient Root: patient keys are not STUDY-level keys.
    let t = template(
        InfoModel::PatientRoot,
        QrLevel::Study,
        TemplateKind::Required,
        None,
    )
    .unwrap();
    assert!(t.get(tags::PATIENT_NAME).is_none());
    assert!(t.get(tags::PATIENT_ID).is_some(), "parent unique key");
    let t = template(
        InfoModel::PatientRoot,
        QrLevel::Patient,
        TemplateKind::Required,
        None,
    )
    .unwrap();
    assert_eq!(
        tag_list(&t),
        [
            tags::QUERY_RETRIEVE_LEVEL,
            tags::PATIENT_NAME,
            tags::PATIENT_ID
        ]
    );
}

#[test]
fn templates_exist_only_where_the_level_and_the_app_do() {
    for model in InfoModel::ALL {
        for level in QrLevel::ALL {
            for kind in TemplateKind::ALL {
                let t = template(model, level, kind, None);
                let expected = level.valid_in(model)
                    && (kind != TemplateKind::AppDefault || model == InfoModel::StudyRoot);
                assert_eq!(t.is_some(), expected, "{model:?} {level:?} {kind:?}");
            }
        }
    }
}

#[test]
fn the_charset_is_a_visible_key() {
    let t = template(
        InfoModel::StudyRoot,
        QrLevel::Study,
        TemplateKind::AppDefault,
        Some("ISO_IR 100"),
    )
    .unwrap();
    assert_eq!(
        t.get(tags::SPECIFIC_CHARACTER_SET)
            .unwrap()
            .to_str()
            .unwrap(),
        "ISO_IR 100"
    );
    let t = template(
        InfoModel::StudyRoot,
        QrLevel::Study,
        TemplateKind::AppDefault,
        None,
    )
    .unwrap();
    assert!(t.get(tags::SPECIFIC_CHARACTER_SET).is_none());
}

#[test]
fn filled_templates_lint_clean() {
    // Also the regression test that the browser's own queries are clean:
    // the DIMSE backend builds them from the App default template.
    for model in InfoModel::ALL {
        for &level in model.levels() {
            for kind in TemplateKind::ALL {
                let Some(t) = filled(model, level, kind) else {
                    continue;
                };
                let lints = lint(&LintContext::new(model, None), &t);
                assert!(lints.is_empty(), "{model:?} {level:?} {kind:?}: {lints:#?}");
            }
        }
    }
}

// ── Lints, one minimal example each ──

#[test]
fn level_lints() {
    let ctx = study_root_ctx(QrLevel::Study);
    let mut obj = study_query_with(vec![]);
    obj.remove_element(tags::QUERY_RETRIEVE_LEVEL);
    assert!(kinds(&obj, &ctx).contains(&LintKind::LevelMissing));

    let obj = study_query_with(vec![DataElement::new(
        tags::QUERY_RETRIEVE_LEVEL,
        VR::CS,
        PrimitiveValue::Strs(["STUDY".into(), "SERIES".into()].into()),
    )]);
    assert!(kinds(&obj, &ctx).contains(&LintKind::LevelMultiValued));

    let obj = study_query_with(vec![DataElement::new(
        tags::QUERY_RETRIEVE_LEVEL,
        VR::CS,
        "FOO",
    )]);
    assert!(kinds(&obj, &ctx).contains(&LintKind::LevelInvalid));

    let obj = study_query_with(vec![DataElement::new(
        tags::QUERY_RETRIEVE_LEVEL,
        VR::CS,
        "PATIENT",
    )]);
    assert!(kinds(&obj, &ctx).contains(&LintKind::LevelNotInModel));
}

#[test]
fn hierarchy_lints() {
    let ctx = study_root_ctx(QrLevel::Series);
    let mut t = template(
        InfoModel::StudyRoot,
        QrLevel::Series,
        TemplateKind::Minimal,
        None,
    )
    .unwrap();
    assert_eq!(kinds(&t, &ctx), [LintKind::ParentKeyEmpty]);

    t.put(DataElement::new(tags::STUDY_INSTANCE_UID, VR::UI, "1.2.*"));
    assert!(kinds(&t, &ctx).contains(&LintKind::ParentKeyNotSingle));

    t.put(DataElement::new(
        tags::STUDY_INSTANCE_UID,
        VR::UI,
        PrimitiveValue::Strs(["1.2".into(), "1.3".into()].into()),
    ));
    assert_eq!(kinds(&t, &ctx), [], "a UID list is allowed above the level");

    t.remove_element(tags::STUDY_INSTANCE_UID);
    assert_eq!(kinds(&t, &ctx), [LintKind::ParentKeyMissing]);

    let mut t = filled(InfoModel::StudyRoot, QrLevel::Series, TemplateKind::Minimal).unwrap();
    t.remove_element(tags::SERIES_INSTANCE_UID);
    assert_eq!(kinds(&t, &ctx), [LintKind::OwnKeyMissing]);
}

#[test]
fn key_level_lints() {
    assert_eq!(
        lints_of(vec![DataElement::new(tags::MODALITY, VR::CS, "")]),
        [LintKind::KeyBelowLevel]
    );
    let mut relational = study_root_ctx(QrLevel::Study);
    relational.relational = true;
    let obj = study_query_with(vec![DataElement::new(tags::MODALITY, VR::CS, "")]);
    assert_eq!(kinds(&obj, &relational), []);

    let mut t = filled(InfoModel::StudyRoot, QrLevel::Series, TemplateKind::Minimal).unwrap();
    t.put(DataElement::new(tags::STUDY_DATE, VR::DA, ""));
    assert_eq!(
        kinds(&t, &study_root_ctx(QrLevel::Series)),
        [LintKind::KeyAboveLevel]
    );

    assert_eq!(
        lints_of(vec![DataElement::new(Tag(0x0009, 0x0010), VR::LO, "")]),
        [LintKind::NotInTable]
    );
    assert_eq!(
        lints_of(vec![DataElement::new(tags::MANUFACTURER, VR::LO, "")]),
        [LintKind::NotInTable]
    );
}

#[test]
fn matching_form_lints() {
    assert_eq!(
        lints_of(vec![DataElement::new(
            tags::NUMBER_OF_STUDY_RELATED_SERIES,
            VR::IS,
            "1-5"
        )]),
        [LintKind::RangeNotAllowed]
    );
    assert_eq!(
        lints_of(vec![DataElement::new(tags::STUDY_DATE, VR::DA, "2024*")]),
        [LintKind::WildcardNotAllowed]
    );
    assert!(
        lints_of(vec![DataElement::new(
            tags::STUDY_INSTANCE_UID,
            VR::UI,
            "1.2.*"
        )])
        .contains(&LintKind::WildcardNotAllowed)
    );
    assert_eq!(
        lints_of(vec![DataElement::new(
            tags::ACCESSION_NUMBER,
            VR::SH,
            PrimitiveValue::Strs(["A1".into(), "A2".into()].into())
        )]),
        [LintKind::ListNotAllowed]
    );
    // Wildcards in a name, a list of study UIDs: fine.
    assert_eq!(
        lints_of(vec![
            DataElement::new(tags::PATIENT_NAME, VR::PN, "Doe^J*"),
            DataElement::new(
                tags::STUDY_INSTANCE_UID,
                VR::UI,
                PrimitiveValue::Strs(["1.2".into(), "1.3".into()].into())
            ),
        ]),
        []
    );
}

#[test]
fn malformed_dates_and_ranges() {
    for bad in [
        "20240231",
        "20240102-20240101",
        "2024-01-01",
        "20240101--",
        "-",
        "2024",
    ] {
        assert_eq!(
            lints_of(vec![DataElement::new(tags::STUDY_DATE, VR::DA, bad)]),
            [LintKind::MalformedValue],
            "{bad}"
        );
    }
    for good in ["20240229", "20240101-20240102", "20240101-", "-20240101"] {
        assert_eq!(
            lints_of(vec![DataElement::new(tags::STUDY_DATE, VR::DA, good)]),
            [],
            "{good}"
        );
    }
}

#[test]
fn value_lints() {
    assert_eq!(
        lints_of(vec![DataElement::new(
            tags::ACCESSION_NUMBER,
            VR::SH,
            "X".repeat(17)
        )]),
        [LintKind::ValueTooLong]
    );
    assert_eq!(
        lints_of(vec![DataElement::new(
            tags::MODALITIES_IN_STUDY,
            VR::CS,
            "ct"
        )]),
        [LintKind::BadCharacters]
    );
    assert_eq!(
        lints_of(vec![DataElement::new(
            tags::STUDY_INSTANCE_UID,
            VR::UI,
            "1.2.x"
        )]),
        [LintKind::BadCharacters]
    );
}

#[test]
fn sequence_with_two_items_is_flagged() {
    let item = || InMemDicomObject::new_empty();
    assert_eq!(
        lints_of(vec![DataElement::new(
            tags::PROCEDURE_CODE_SEQUENCE,
            VR::SQ,
            DataSetSequence::from(vec![item(), item()])
        )]),
        [LintKind::SequenceItems]
    );
    assert_eq!(
        lints_of(vec![DataElement::new(
            tags::PROCEDURE_CODE_SEQUENCE,
            VR::SQ,
            DataSetSequence::from(vec![item()])
        )]),
        []
    );
}

#[test]
fn non_ascii_without_charset_is_flagged() {
    let mut obj = study_query_with(vec![DataElement::new(tags::PATIENT_NAME, VR::PN, "Müller")]);
    obj.remove_element(tags::SPECIFIC_CHARACTER_SET);
    assert_eq!(
        kinds(&obj, &study_root_ctx(QrLevel::Study)),
        [LintKind::CharsetMissing]
    );
}

#[test]
fn date_and_time_ranges_are_independent_without_negotiation() {
    let extra = || {
        vec![
            DataElement::new(tags::STUDY_DATE, VR::DA, "20240101-20240102"),
            DataElement::new(tags::STUDY_TIME, VR::TM, "2200-2359"),
        ]
    };
    assert_eq!(lints_of(extra()), [LintKind::DateTimeIndependent]);
    let mut combined = study_root_ctx(QrLevel::Study);
    combined.combined_datetime = true;
    assert_eq!(kinds(&study_query_with(extra()), &combined), []);
    // A date range with a universal time key is just a date range.
    assert_eq!(
        lints_of(vec![
            DataElement::new(tags::STUDY_DATE, VR::DA, "20240101-20240102"),
            DataElement::new(tags::STUDY_TIME, VR::TM, ""),
        ]),
        []
    );
}

#[test]
fn the_level_hint_stands_in_for_a_missing_level() {
    let mut t = template(
        InfoModel::StudyRoot,
        QrLevel::Series,
        TemplateKind::Minimal,
        None,
    )
    .unwrap();
    t.remove_element(tags::QUERY_RETRIEVE_LEVEL);
    let hinted = kinds(&t, &study_root_ctx(QrLevel::Series));
    assert_eq!(hinted, [LintKind::LevelMissing, LintKind::ParentKeyEmpty]);
    let unhinted = kinds(&t, &LintContext::new(InfoModel::StudyRoot, None));
    assert_eq!(unhinted, [LintKind::LevelMissing]);
}

// ── MatchKind ──

#[test]
fn match_kind_covers_every_form() {
    use MatchKind::*;
    let cases: &[(VR, &str, MatchKind)] = &[
        (VR::PN, "", Universal),
        (VR::PN, "  ", Universal),
        (VR::LO, "\"\"", EmptyValue),
        (VR::PN, "Doe^John", Single),
        (VR::PN, "Smith-Jones", Single),
        (VR::PN, "Doe*", Wildcard),
        (VR::SH, "A?1", Wildcard),
        (VR::DA, "20240101-20240131", Range),
        (VR::DA, "20240101-", Range),
        (VR::DA, "-20240101", Range),
        (VR::DA, "20240101", Single),
        (VR::TM, "0800-1700", Range),
        (VR::DT, "20240101-20240102", Range),
        (VR::DT, "20240101120000-0500", Single),
        (VR::IS, "-5", Single),
        (VR::DS, "1.5E-3", Single),
        (VR::IS, "1-5", Range),
        (VR::UI, "1.2\\1.3", List),
        (VR::CS, "CT\\MR", List),
        (VR::SQ, "", Sequence),
    ];
    for &(vr, value, expected) in cases {
        assert_eq!(match_kind(vr, value), expected, "{vr} `{value}`");
    }
}

#[test]
fn temporal_validation() {
    let ok: &[(VR, &str)] = &[
        (VR::TM, "07"),
        (VR::TM, "0730"),
        (VR::TM, "073059.123456"),
        (VR::TM, "235960"),
        (VR::TM, "0800-1700"),
        (VR::TM, "2200-0200"),
        (VR::DT, "2024"),
        (VR::DT, "20240229235959.5+0100"),
        (VR::DT, "2024-2025"),
        (VR::DT, "202401-"),
    ];
    for &(vr, v) in ok {
        assert_eq!(validate_temporal(vr, v), Ok(()), "{vr} `{v}`");
    }
    let bad: &[(VR, &str)] = &[
        (VR::TM, "24"),
        (VR::TM, "0760"),
        (VR::TM, "07:30"),
        (VR::TM, "0730.5"),
        (VR::DT, "202413"),
        (VR::DT, "2024+1500"),
        (VR::DT, "2025-2024"),
        (VR::DA, "-"),
    ];
    for &(vr, v) in bad {
        assert!(validate_temporal(vr, v).is_err(), "{vr} `{v}` accepted");
    }
}

// ── Local matching (the response diff) ──

#[test]
fn value_matches_follows_the_matching_rules() {
    let cases: &[(VR, &str, &str, Option<bool>)] = &[
        (VR::PN, "", "anything", Some(true)),
        (VR::LO, "\"\"", "", Some(true)),
        (VR::LO, "\"\"", "x", Some(false)),
        (VR::CS, "CT", "CT", Some(true)),
        (VR::CS, "CT", "MR", Some(false)),
        (VR::CS, "CT", "MR\\CT", Some(true)),
        (VR::PN, "doe^john", "DOE^JOHN", Some(true)),
        (VR::PN, "Doe*", "Doe^John", Some(true)),
        (VR::PN, "D?e*", "Dxe^J", Some(true)),
        (VR::PN, "Doe*", "Smith", Some(false)),
        (VR::UI, "1.2\\1.3", "1.3", Some(true)),
        (VR::UI, "1.2\\1.3", "1.4", Some(false)),
        (VR::DA, "20240101-20240131", "20240115", Some(true)),
        (VR::DA, "20240101-20240131", "20240201", Some(false)),
        (VR::DA, "20240101-", "20991231", Some(true)),
        (VR::DA, "-20240101", "20240102", Some(false)),
        (VR::TM, "2200-0200", "2330", Some(true)),
        (VR::TM, "2200-0200", "1200", Some(false)),
        (VR::DA, "20240101-20240131", "garbage", None),
        (VR::IS, "1-5", "3", None),
        (VR::SQ, "", "", None),
    ];
    for &(vr, q, r, expected) in cases {
        assert_eq!(value_matches(vr, q, r), expected, "{vr} `{q}` vs `{r}`");
    }
}

#[test]
fn range_parts_split_where_the_matcher_does() {
    assert_eq!(
        range_parts(VR::DA, "20240101-"),
        Some(("20240101".to_owned(), String::new()))
    );
    assert_eq!(range_parts(VR::DA, "20240101"), None);
    assert_eq!(range_parts(VR::DA, "1-2-3"), None);
    assert_eq!(
        range_parts(VR::DT, "2024-2025"),
        Some(("2024".to_owned(), "2025".to_owned()))
    );
    assert_eq!(range_parts(VR::LO, "a-b"), None);
}
