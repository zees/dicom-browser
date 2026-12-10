//! Identifier templates (plan-83 D4): the minimum identifier for a model and
//! level, which the user then edits freely.

use super::tables::{KeyKind, keys_of};
use super::{InfoModel, QrLevel};
use crate::dicomhelper::dicom_edit::dictionary_vr;
use dicom_core::value::PrimitiveValue;
use dicom_core::{DataElement, Tag, VR};
use dicom_dictionary_std::tags;
use dicom_object::InMemDicomObject;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateKind {
    /// QueryRetrieveLevel, the unique keys of every level above (empty: the
    /// user must fill them) and the level's own unique key as universal match.
    Minimal,
    /// Minimal + every Required key of the level.
    Required,
    /// What the browser itself sends at this level (Study Root only), so a
    /// normal query can be reproduced and then mutated.
    AppDefault,
}

impl TemplateKind {
    pub const ALL: [TemplateKind; 3] = [
        TemplateKind::Minimal,
        TemplateKind::Required,
        TemplateKind::AppDefault,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TemplateKind::Minimal => "Minimal",
            TemplateKind::Required => "Required keys",
            TemplateKind::AppDefault => "App default",
        }
    }
}

/// The keys the browser's own Study Root C-FIND identifiers carry, besides
/// QueryRetrieveLevel and SpecificCharacterSet, per level. The DIMSE backend
/// builds its identifiers from these (`backend::dimse`), so the "App default"
/// template is what it sends, by construction. IMAGE level: the keys every
/// instance query has; the backend adds per-modality ones on top.
pub static APP_DEFAULT_KEYS: [(QrLevel, &[Tag]); 3] = [
    (
        QrLevel::Study,
        &[
            tags::STUDY_INSTANCE_UID,
            tags::STUDY_DATE,
            tags::STUDY_DESCRIPTION,
            tags::ACCESSION_NUMBER,
            tags::PATIENT_NAME,
            tags::PATIENT_ID,
            tags::PATIENT_BIRTH_DATE,
            tags::PATIENT_SEX,
            tags::MODALITIES_IN_STUDY,
            tags::NUMBER_OF_STUDY_RELATED_SERIES,
            tags::NUMBER_OF_STUDY_RELATED_INSTANCES,
        ],
    ),
    (
        QrLevel::Series,
        &[
            tags::STUDY_INSTANCE_UID,
            tags::SERIES_INSTANCE_UID,
            tags::SERIES_NUMBER,
            tags::MODALITY,
            tags::SERIES_DESCRIPTION,
            tags::SERIES_DATE,
            tags::SERIES_TIME,
            tags::NUMBER_OF_SERIES_RELATED_INSTANCES,
        ],
    ),
    (
        QrLevel::Image,
        &[
            tags::STUDY_INSTANCE_UID,
            tags::SERIES_INSTANCE_UID,
            tags::SOP_INSTANCE_UID,
            tags::SOP_CLASS_UID,
            tags::INSTANCE_NUMBER,
        ],
    ),
];

/// [`APP_DEFAULT_KEYS`] of `level`; `None` at PATIENT level, which the
/// browser never queries.
pub fn app_default_keys(level: QrLevel) -> Option<&'static [Tag]> {
    APP_DEFAULT_KEYS
        .iter()
        .find(|(l, _)| *l == level)
        .map(|(_, keys)| *keys)
}

/// An empty (universal-match) element of `tag`, with the dictionary's VR.
/// Private or ambiguous tags get UN; templates only use standard tags.
pub(super) fn empty_key(tag: Tag) -> DataElement<InMemDicomObject> {
    let vr = dictionary_vr(tag).unwrap_or(VR::UN);
    DataElement::new(tag, vr, PrimitiveValue::Empty)
}

/// The template identifier for `model` × `level` × `kind`, with
/// SpecificCharacterSet set to `charset` when given (plan-83 D3: a visible
/// key the user may edit or delete, never added behind their back).
///
/// `None` when the level does not exist in the model (PATIENT in Study Root),
/// or for [`TemplateKind::AppDefault`] where the browser has no query of its
/// own (Patient Root, PATIENT level).
pub fn template(
    model: InfoModel,
    level: QrLevel,
    kind: TemplateKind,
    charset: Option<&str>,
) -> Option<InMemDicomObject> {
    if !level.valid_in(model) {
        return None;
    }
    let mut keys: Vec<Tag> = match kind {
        TemplateKind::AppDefault => {
            if model != InfoModel::StudyRoot {
                return None;
            }
            app_default_keys(level)?.to_vec()
        }
        TemplateKind::Minimal | TemplateKind::Required => {
            let mut keys: Vec<Tag> = level
                .parents(model)
                .chain(std::iter::once(level))
                .filter_map(|l| l.unique_key(model))
                .collect();
            if kind == TemplateKind::Required {
                keys.extend(keys_of(model, level, KeyKind::Required));
            }
            keys
        }
    };
    keys.push(tags::QUERY_RETRIEVE_LEVEL);
    let mut obj = InMemDicomObject::from_element_iter(keys.into_iter().map(empty_key));
    obj.put(DataElement::new(
        tags::QUERY_RETRIEVE_LEVEL,
        VR::CS,
        level.code(),
    ));
    if let Some(cs) = charset {
        obj.put(DataElement::new(tags::SPECIFIC_CHARACTER_SET, VR::CS, cs));
    }
    Some(obj)
}
