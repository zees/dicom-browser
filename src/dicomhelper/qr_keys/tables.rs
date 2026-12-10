//! The Query/Retrieve key tables (PS3.4 C.6.1.1.x Patient Root,
//! C.6.2.1.x Study Root), transcribed by hand.
//!
//! Each table ends in "all other attributes at this level: O". The rows here
//! are the keys the tables name plus the level's attributes the app itself
//! queries (RT labels, image geometry, …), so the browser's own identifiers
//! lint clean. A key not listed is not wrong, only unknown to the linter
//! ([`LintKind::NotInTable`](super::LintKind::NotInTable)). VRs come from the
//! dictionary, never from here.

use super::{InfoModel, QrLevel};
use dicom_core::Tag;
use dicom_dictionary_std::tags;

/// The key type a table gives an attribute (PS3.4 C.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyKind {
    /// U: identifies the entity at its level.
    Unique,
    /// R: an SCP must support matching on it.
    Required,
    /// O: an SCP may support it, or ignore it.
    Optional,
}

/// One row: the level the attribute belongs to in Patient Root, and its key
/// type in each model (`None`: not a key of that model). In Study Root the
/// PATIENT-level rows sit at STUDY level ([`key_spec`]).
#[derive(Debug, Clone, Copy)]
pub struct QrKey {
    pub tag: Tag,
    pub level: QrLevel,
    pub patient_root: Option<KeyKind>,
    pub study_root: Option<KeyKind>,
}

const fn row(tag: Tag, level: QrLevel, pr: KeyKind, sr: KeyKind) -> QrKey {
    QrKey {
        tag,
        level,
        patient_root: Some(pr),
        study_root: Some(sr),
    }
}

/// A row with the same key type in both models.
const fn both(tag: Tag, level: QrLevel, kind: KeyKind) -> QrKey {
    row(tag, level, kind, kind)
}

use KeyKind::{Optional as O, Required as R, Unique as U};
use QrLevel::{Image, Patient, Series, Study};

pub static KEYS: &[QrKey] = &[
    // ── PATIENT (C.6.1.1.2, Table C.6-1; in Study Root part of the STUDY
    //    level, Table C.6-5, where Patient ID is Required, not Unique) ──
    row(tags::PATIENT_NAME, Patient, R, R),
    row(tags::PATIENT_ID, Patient, U, R),
    both(tags::ISSUER_OF_PATIENT_ID, Patient, O),
    both(tags::ISSUER_OF_PATIENT_ID_QUALIFIERS_SEQUENCE, Patient, O),
    both(tags::REFERENCED_PATIENT_SEQUENCE, Patient, O),
    both(tags::PATIENT_BIRTH_DATE, Patient, O),
    both(tags::PATIENT_BIRTH_TIME, Patient, O),
    both(tags::PATIENT_SEX, Patient, O),
    both(tags::OTHER_PATIENT_I_DS_SEQUENCE, Patient, O),
    both(tags::OTHER_PATIENT_NAMES, Patient, O),
    both(tags::PATIENT_COMMENTS, Patient, O),
    both(tags::NUMBER_OF_PATIENT_RELATED_STUDIES, Patient, O),
    both(tags::NUMBER_OF_PATIENT_RELATED_SERIES, Patient, O),
    both(tags::NUMBER_OF_PATIENT_RELATED_INSTANCES, Patient, O),
    // ── STUDY (C.6.1.1.3, Table C.6-2 / C.6.2.1.2, Table C.6-5) ──
    both(tags::STUDY_DATE, Study, R),
    both(tags::STUDY_TIME, Study, R),
    both(tags::ACCESSION_NUMBER, Study, R),
    both(tags::STUDY_ID, Study, R),
    both(tags::STUDY_INSTANCE_UID, Study, U),
    both(tags::ISSUER_OF_ACCESSION_NUMBER_SEQUENCE, Study, O),
    both(tags::MODALITIES_IN_STUDY, Study, O),
    both(tags::SOP_CLASSES_IN_STUDY, Study, O),
    both(tags::ANATOMIC_REGIONS_IN_STUDY_CODE_SEQUENCE, Study, O),
    both(tags::REFERRING_PHYSICIAN_NAME, Study, O),
    both(tags::STUDY_DESCRIPTION, Study, O),
    both(tags::PROCEDURE_CODE_SEQUENCE, Study, O),
    both(tags::NAME_OF_PHYSICIANS_READING_STUDY, Study, O),
    both(tags::ADMITTING_DIAGNOSES_DESCRIPTION, Study, O),
    both(tags::REFERENCED_STUDY_SEQUENCE, Study, O),
    both(tags::PATIENT_AGE, Study, O),
    both(tags::PATIENT_SIZE, Study, O),
    both(tags::PATIENT_WEIGHT, Study, O),
    both(tags::OCCUPATION, Study, O),
    both(tags::ADDITIONAL_PATIENT_HISTORY, Study, O),
    both(tags::NUMBER_OF_STUDY_RELATED_SERIES, Study, O),
    both(tags::NUMBER_OF_STUDY_RELATED_INSTANCES, Study, O),
    // ── SERIES (C.6.1.1.4, Table C.6-3) ──
    both(tags::MODALITY, Series, R),
    both(tags::SERIES_NUMBER, Series, R),
    both(tags::SERIES_INSTANCE_UID, Series, U),
    both(tags::NUMBER_OF_SERIES_RELATED_INSTANCES, Series, O),
    both(tags::PERFORMED_PROCEDURE_STEP_START_DATE, Series, O),
    both(tags::PERFORMED_PROCEDURE_STEP_START_TIME, Series, O),
    both(tags::REQUEST_ATTRIBUTES_SEQUENCE, Series, O),
    // General Series module attributes ("all other attributes", O)
    both(tags::SERIES_DATE, Series, O),
    both(tags::SERIES_TIME, Series, O),
    both(tags::SERIES_DESCRIPTION, Series, O),
    both(tags::BODY_PART_EXAMINED, Series, O),
    both(tags::LATERALITY, Series, O),
    both(tags::PROTOCOL_NAME, Series, O),
    both(tags::OPERATORS_NAME, Series, O),
    both(tags::PERFORMING_PHYSICIAN_NAME, Series, O),
    // ── IMAGE (C.6.1.1.5, Table C.6-4) ──
    both(tags::INSTANCE_NUMBER, Image, R),
    both(tags::SOP_INSTANCE_UID, Image, U),
    both(tags::SOP_CLASS_UID, Image, O),
    both(tags::AVAILABLE_TRANSFER_SYNTAX_UID, Image, O),
    both(tags::ALTERNATE_REPRESENTATION_SEQUENCE, Image, O),
    both(tags::RELATED_GENERAL_SOP_CLASS_UID, Image, O),
    both(tags::CONCEPT_NAME_CODE_SEQUENCE, Image, O),
    both(tags::CONTENT_TEMPLATE_SEQUENCE, Image, O),
    both(tags::CONTAINER_IDENTIFIER, Image, O),
    both(tags::SPECIMEN_DESCRIPTION_SEQUENCE, Image, O),
    // Instance-level module attributes ("all other attributes", O), among
    // them every key the browser asks for per modality.
    both(tags::INSTANCE_CREATION_DATE, Image, O),
    both(tags::INSTANCE_CREATION_TIME, Image, O),
    both(tags::CONTENT_DATE, Image, O),
    both(tags::CONTENT_TIME, Image, O),
    both(tags::ACQUISITION_DATE, Image, O),
    both(tags::ACQUISITION_TIME, Image, O),
    both(tags::IMAGE_TYPE, Image, O),
    both(tags::ROWS, Image, O),
    both(tags::COLUMNS, Image, O),
    both(tags::NUMBER_OF_FRAMES, Image, O),
    both(tags::IMAGE_POSITION_PATIENT, Image, O),
    both(tags::IMAGE_ORIENTATION_PATIENT, Image, O),
    both(tags::SLICE_LOCATION, Image, O),
    both(tags::STRUCTURE_SET_LABEL, Image, O),
    both(tags::STRUCTURE_SET_NAME, Image, O),
    both(tags::STRUCTURE_SET_DATE, Image, O),
    both(tags::STRUCTURE_SET_TIME, Image, O),
    both(tags::RT_PLAN_LABEL, Image, O),
    both(tags::RT_PLAN_NAME, Image, O),
    both(tags::RT_PLAN_DESCRIPTION, Image, O),
    both(tags::RT_PLAN_DATE, Image, O),
    both(tags::RT_PLAN_TIME, Image, O),
    both(tags::PLAN_INTENT, Image, O),
    both(tags::TREATMENT_SITE, Image, O),
    both(tags::DOSE_TYPE, Image, O),
    both(tags::DOSE_COMMENT, Image, O),
    both(tags::DOSE_SUMMATION_TYPE, Image, O),
    both(tags::COMPLETION_FLAG, Image, O),
    both(tags::VERIFICATION_FLAG, Image, O),
];

/// Attributes that belong to no level: allowed in every identifier
/// (QueryRetrieveLevel itself, the character set and timezone that qualify
/// the matching keys, and the location keys an SCP returns at every level,
/// PS3.4 C.4.1.1.3.2).
pub static CONTROL_KEYS: &[Tag] = &[
    tags::SPECIFIC_CHARACTER_SET,
    tags::QUERY_RETRIEVE_LEVEL,
    tags::QUERY_RETRIEVE_VIEW,
    tags::RETRIEVE_AE_TITLE,
    tags::INSTANCE_AVAILABILITY,
    tags::TIMEZONE_OFFSET_FROM_UTC,
    tags::RETRIEVE_URL,
    tags::STORAGE_MEDIA_FILE_SET_ID,
    tags::STORAGE_MEDIA_FILE_SET_UID,
];

pub fn is_control_key(tag: Tag) -> bool {
    CONTROL_KEYS.contains(&tag)
}

/// The level `tag` belongs to in `model` and its key type there; `None` when
/// the model's tables do not list it.
pub fn key_spec(model: InfoModel, tag: Tag) -> Option<(QrLevel, KeyKind)> {
    let row = KEYS.iter().find(|k| k.tag == tag)?;
    match model {
        InfoModel::PatientRoot => row.patient_root.map(|kind| (row.level, kind)),
        InfoModel::StudyRoot => row
            .study_root
            .map(|kind| (row.level.max(QrLevel::Study), kind)),
    }
}

/// The rows of `level` in `model` with key type `kind`, in table order.
pub(super) fn keys_of(
    model: InfoModel,
    level: QrLevel,
    kind: KeyKind,
) -> impl Iterator<Item = Tag> {
    KEYS.iter()
        .filter(move |k| key_spec(model, k.tag) == Some((level, kind)))
        .map(|k| k.tag)
}
