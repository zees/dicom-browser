//! C-FIND identifiers for the query editor (plan-83 phase 1).
//!
//! The Query/Retrieve key tables of PS3.4 C.6 ([`tables`]), the identifier
//! templates built from them ([`template`]), how an SCP should read each
//! matching key ([`matching`]) and a linter that names everything in an
//! identifier the standard does not allow ([`lint`]).
//!
//! The editor sends what the user built (plan-83 D3), so nothing here rejects
//! or repairs an identifier: lints are warnings, the identifier goes out as is.

mod document;
mod exchange;
mod lint;
mod matching;
mod qido;
mod ranges;
mod tables;
mod template;

pub use document::{
    QUERY_FORMAT, QUERY_VERSION, StoredQuery, identifier_from_json, identifier_to_json, parse_query,
};
pub use exchange::{FindscuTarget, findscu_command, identifier_file, identifier_from_file};
pub use lint::{Lint, LintContext, LintKind, lint, paired_time};
pub use matching::{
    MatchKind, element_match_kind, match_kind, range_parts, validate_temporal, value_matches,
};
pub use qido::{QidoOptions, QidoQuery, qido_query};
pub use ranges::{DatePreset, compose_range, resolve_presets};
pub use tables::{CONTROL_KEYS, KEYS, KeyKind, QrKey, is_control_key, key_spec};
pub use template::{APP_DEFAULT_KEYS, TemplateKind, app_default_keys, template};

use dicom_core::Tag;
use dicom_dictionary_std::{tags, uids};

/// A Query/Retrieve information model. Patient/Study Only is retired and left
/// out; Modality Worklist and UPS are follow-ups (plan-83 §11).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InfoModel {
    PatientRoot,
    StudyRoot,
}

impl InfoModel {
    pub const ALL: [InfoModel; 2] = [InfoModel::PatientRoot, InfoModel::StudyRoot];

    /// The C-FIND SOP class of this model.
    pub fn find_sop_class(self) -> &'static str {
        match self {
            InfoModel::PatientRoot => uids::PATIENT_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_FIND,
            InfoModel::StudyRoot => uids::STUDY_ROOT_QUERY_RETRIEVE_INFORMATION_MODEL_FIND,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            InfoModel::PatientRoot => "Patient Root",
            InfoModel::StudyRoot => "Study Root",
        }
    }

    /// The levels this model has, top first.
    pub fn levels(self) -> &'static [QrLevel] {
        match self {
            InfoModel::PatientRoot => &QrLevel::ALL,
            InfoModel::StudyRoot => &QrLevel::ALL[1..],
        }
    }
}

/// A Query/Retrieve level, top first: the derived `Ord` is the hierarchy
/// (`Patient < Study < Series < Image`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QrLevel {
    Patient,
    Study,
    Series,
    Image,
}

impl QrLevel {
    pub const ALL: [QrLevel; 4] = [
        QrLevel::Patient,
        QrLevel::Study,
        QrLevel::Series,
        QrLevel::Image,
    ];

    /// The QueryRetrieveLevel (0008,0052) value.
    pub fn code(self) -> &'static str {
        match self {
            QrLevel::Patient => "PATIENT",
            QrLevel::Study => "STUDY",
            QrLevel::Series => "SERIES",
            QrLevel::Image => "IMAGE",
        }
    }

    /// Parse a QueryRetrieveLevel value, ignoring padding. Exact upper case:
    /// CS is case-sensitive, and `study` is not a level an SCP has to know.
    pub fn from_code(s: &str) -> Option<QrLevel> {
        let s = s.trim_matches([' ', '\0']);
        QrLevel::ALL.into_iter().find(|l| l.code() == s)
    }

    /// Study Root has no PATIENT level: its patient keys sit at STUDY level.
    pub fn valid_in(self, model: InfoModel) -> bool {
        model.levels().contains(&self)
    }

    /// The level's unique key in `model`; `None` for PATIENT in Study Root,
    /// which has no such level.
    pub fn unique_key(self, model: InfoModel) -> Option<Tag> {
        if !self.valid_in(model) {
            return None;
        }
        Some(match self {
            QrLevel::Patient => tags::PATIENT_ID,
            QrLevel::Study => tags::STUDY_INSTANCE_UID,
            QrLevel::Series => tags::SERIES_INSTANCE_UID,
            QrLevel::Image => tags::SOP_INSTANCE_UID,
        })
    }

    /// The levels above this one in `model`, top first.
    pub fn parents(self, model: InfoModel) -> impl Iterator<Item = QrLevel> {
        model.levels().iter().copied().filter(move |l| *l < self)
    }
}

#[cfg(test)]
mod tests;
