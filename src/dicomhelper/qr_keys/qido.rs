//! A C-FIND identifier as a QIDO-RS request (plan-83 phase 4, PS3.18 §8.3.4).
//!
//! QIDO-RS cannot say everything an identifier can, and the reverse is also
//! true: there is no PATIENT resource and no information model, while `limit`,
//! `offset` and `fuzzymatching` exist only on the web. The translation goes as
//! far as it can and names what it changed in [`QidoQuery::notes`]; the query
//! editor shows the result and lets the user edit it as text.

use dicom_core::header::Header;
use dicom_core::value::Value;
use dicom_core::{Tag, VR};
use dicom_dictionary_std::tags;
use dicom_object::InMemDicomObject;
use dicom_object::mem::InMemElement;

use super::{InfoModel, MatchKind, QrLevel, match_kind};
use crate::dicomhelper::dicom_edit::dictionary_keyword;

/// The query parameters that exist only on the web.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QidoOptions {
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub fuzzy: bool,
    /// `includefield=all` in place of one `includefield` per universal key.
    pub include_all: bool,
}

/// A QIDO-RS request relative to the service's base URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QidoQuery {
    /// `studies`, `studies/{uid}/series`, … (no leading slash).
    pub resource: String,
    /// Unencoded `(name, value)` pairs, in the order they are sent.
    pub params: Vec<(String, String)>,
    /// What the translation left out or changed.
    pub notes: Vec<String>,
}

impl QidoQuery {
    /// `resource?name=value&…`, percent-encoded, as it is appended to the
    /// base URL.
    pub fn target(&self) -> String {
        if self.params.is_empty() {
            return self.resource.clone();
        }
        let query: Vec<String> = self
            .params
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
            .collect();
        format!("{}?{}", self.resource, query.join("&"))
    }
}

/// Translate `identifier` into a QIDO-RS request. The level is the
/// identifier's QueryRetrieveLevel, `level_hint` when it has none.
///
/// Keys with a value become `{keyword}={value}`; universal keys become
/// `includefield`; a sequence's keys become dotted paths. The parent UIDs of
/// the level move into the resource path when they are single values. `Err`
/// when no resource fits: a PATIENT level, or a level value QIDO-RS does not
/// know.
pub fn qido_query(
    model: InfoModel,
    level_hint: QrLevel,
    identifier: &InMemDicomObject,
    options: &QidoOptions,
) -> Result<QidoQuery, String> {
    let mut notes = Vec::new();
    let level = match identifier.get(tags::QUERY_RETRIEVE_LEVEL) {
        Some(elem) => {
            let text = primitive_text(elem).unwrap_or_default();
            QrLevel::from_code(&text).ok_or_else(|| {
                format!(
                    "QueryRetrieveLevel `{}` names no QIDO-RS resource",
                    text.trim()
                )
            })?
        }
        None => {
            notes.push(format!(
                "No QueryRetrieveLevel: the {} resource is used",
                level_hint.code()
            ));
            level_hint
        }
    };
    if level == QrLevel::Patient {
        return Err("QIDO-RS has no patient resource: query at STUDY level, \
                    where the patient keys are matched too"
            .to_owned());
    }
    if model == InfoModel::PatientRoot {
        notes.push(
            "QIDO-RS has no information models: the keys go to the resource as they are".to_owned(),
        );
    }

    // A parent UID goes into the path when it is one plain value.
    let path_uid = |tag: Tag| -> Option<String> {
        let text = identifier.get(tag).and_then(primitive_text)?;
        (match_kind(VR::UI, &text) == MatchKind::Single).then(|| text.trim().to_owned())
    };
    let study = (level > QrLevel::Study)
        .then(|| path_uid(tags::STUDY_INSTANCE_UID))
        .flatten();
    let series = (level == QrLevel::Image && study.is_some())
        .then(|| path_uid(tags::SERIES_INSTANCE_UID))
        .flatten();
    let leaf = match level {
        QrLevel::Patient | QrLevel::Study => "studies",
        QrLevel::Series => "series",
        QrLevel::Image => "instances",
    };
    let resource = match (&study, &series) {
        (Some(st), Some(se)) => format!("studies/{st}/series/{se}/{leaf}"),
        (Some(st), None) => format!("studies/{st}/{leaf}"),
        _ => leaf.to_owned(),
    };
    let in_path = |tag: Tag| {
        (tag == tags::STUDY_INSTANCE_UID && study.is_some())
            || (tag == tags::SERIES_INSTANCE_UID && series.is_some())
    };

    let mut matching = Vec::new();
    let mut include = Vec::new();
    for elem in identifier.iter() {
        let tag = elem.tag();
        if tag == tags::QUERY_RETRIEVE_LEVEL || in_path(tag) {
            continue;
        }
        if tag == tags::SPECIFIC_CHARACTER_SET {
            notes.push("SpecificCharacterSet is left out: QIDO-RS is UTF-8".to_owned());
            continue;
        }
        walk(elem, "", &mut matching, &mut include);
    }

    let mut params = matching;
    if options.include_all {
        params.push(("includefield".to_owned(), "all".to_owned()));
    } else {
        params.extend(include.into_iter().map(|p| ("includefield".to_owned(), p)));
    }
    if options.fuzzy {
        params.push(("fuzzymatching".to_owned(), "true".to_owned()));
    }
    if let Some(n) = options.limit {
        params.push(("limit".to_owned(), n.to_string()));
    }
    if let Some(n) = options.offset {
        params.push(("offset".to_owned(), n.to_string()));
    }
    Ok(QidoQuery {
        resource,
        params,
        notes,
    })
}

/// One element: a matching parameter, an `includefield`, or (a sequence)
/// its first item's keys under a dotted prefix.
fn walk(
    elem: &InMemElement,
    prefix: &str,
    matching: &mut Vec<(String, String)>,
    include: &mut Vec<String>,
) {
    let name = format!("{prefix}{}", attribute_id(elem.tag()));
    match elem.value() {
        Value::Sequence(seq) => match seq.items().first() {
            Some(item) if item.iter().next().is_some() => {
                let nested = format!("{name}.");
                for e in item.iter() {
                    walk(e, &nested, matching, include);
                }
            }
            _ => include.push(name),
        },
        _ => {
            let text = primitive_text(elem).unwrap_or_default();
            let value = text.trim_matches([' ', '\0']);
            if value.is_empty() {
                include.push(name);
            } else if elem.vr() == VR::UI {
                // UID list matching is comma-separated on the web.
                matching.push((name, value.replace('\\', ",")));
            } else {
                matching.push((name, value.to_owned()));
            }
        }
    }
}

/// The keyword, or `ggggeeee` for a tag the dictionary does not name.
fn attribute_id(tag: Tag) -> String {
    match dictionary_keyword(tag) {
        Some(kw) => kw.to_owned(),
        None => format!("{:04X}{:04X}", tag.group(), tag.element()),
    }
}

fn primitive_text(elem: &InMemElement) -> Option<String> {
    match elem.value() {
        Value::Primitive(pv) => Some(pv.to_str().into_owned()),
        _ => None,
    }
}

/// Percent-encode a query component. Characters a query value may carry as
/// they are (`*`, `,`, `^`, …) stay readable; the delimiters `&`, `=`, `+`,
/// `#`, `%`, space and anything non-ASCII are encoded.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'*'
            | b','
            | b':'
            | b'/'
            | b'^'
            | b'?'
            | b'!'
            | b'@'
            | b'('
            | b')' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dicomhelper::qr_keys::{TemplateKind, template};
    use dicom_core::DataElement;
    use dicom_core::value::DataSetSequence;

    fn put(obj: &mut InMemDicomObject, tag: Tag, vr: VR, v: &str) {
        obj.put(DataElement::new(tag, vr, v));
    }

    fn param<'a>(q: &'a QidoQuery, name: &str) -> Vec<&'a str> {
        q.params
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    fn app_default(level: QrLevel) -> InMemDicomObject {
        template(
            InfoModel::StudyRoot,
            level,
            TemplateKind::AppDefault,
            Some("ISO_IR 192"),
        )
        .unwrap()
    }

    #[test]
    fn a_study_query_matches_its_values_and_includes_its_universal_keys() {
        let mut id = app_default(QrLevel::Study);
        put(&mut id, tags::PATIENT_NAME, VR::PN, "*doe*");
        let q = qido_query(
            InfoModel::StudyRoot,
            QrLevel::Study,
            &id,
            &QidoOptions::default(),
        )
        .unwrap();
        assert_eq!(q.resource, "studies");
        assert_eq!(param(&q, "PatientName"), ["*doe*"]);
        let include = param(&q, "includefield");
        assert!(include.contains(&"StudyInstanceUID"), "{include:?}");
        assert!(!include.contains(&"PatientName"));
        assert!(!include.contains(&"QueryRetrieveLevel"));
        assert!(param(&q, "SpecificCharacterSet").is_empty());
        assert!(q.notes.iter().any(|n| n.contains("SpecificCharacterSet")));
        // Matching parameters come before the includefields.
        assert_eq!(q.params[0].0, "PatientName");
    }

    #[test]
    fn single_parent_uids_move_into_the_path() {
        let mut id = app_default(QrLevel::Image);
        put(&mut id, tags::STUDY_INSTANCE_UID, VR::UI, "1.2");
        put(&mut id, tags::SERIES_INSTANCE_UID, VR::UI, "1.2.3");
        let opts = QidoOptions::default();
        let q = qido_query(InfoModel::StudyRoot, QrLevel::Image, &id, &opts).unwrap();
        assert_eq!(q.resource, "studies/1.2/series/1.2.3/instances");
        assert!(param(&q, "StudyInstanceUID").is_empty());
        assert!(param(&q, "SeriesInstanceUID").is_empty());

        // Without a study, the series UID cannot be in the path.
        id.remove_element(tags::STUDY_INSTANCE_UID);
        let q = qido_query(InfoModel::StudyRoot, QrLevel::Image, &id, &opts).unwrap();
        assert_eq!(q.resource, "instances");
        assert_eq!(param(&q, "SeriesInstanceUID"), ["1.2.3"]);

        let mut id = app_default(QrLevel::Series);
        put(&mut id, tags::STUDY_INSTANCE_UID, VR::UI, "1.2");
        let q = qido_query(InfoModel::StudyRoot, QrLevel::Series, &id, &opts).unwrap();
        assert_eq!(q.resource, "studies/1.2/series");
    }

    #[test]
    fn a_uid_list_stays_a_parameter_and_is_comma_separated() {
        let mut id = app_default(QrLevel::Series);
        put(&mut id, tags::STUDY_INSTANCE_UID, VR::UI, "1.2\\1.3");
        let q = qido_query(
            InfoModel::StudyRoot,
            QrLevel::Series,
            &id,
            &QidoOptions::default(),
        )
        .unwrap();
        assert_eq!(q.resource, "series");
        assert_eq!(param(&q, "StudyInstanceUID"), ["1.2,1.3"]);
    }

    #[test]
    fn levels_without_a_resource_are_errors() {
        let opts = QidoOptions::default();
        let mut id = InMemDicomObject::new_empty();
        put(&mut id, tags::QUERY_RETRIEVE_LEVEL, VR::CS, "PATIENT");
        assert!(qido_query(InfoModel::PatientRoot, QrLevel::Patient, &id, &opts).is_err());
        put(&mut id, tags::QUERY_RETRIEVE_LEVEL, VR::CS, "FOO");
        let err = qido_query(InfoModel::StudyRoot, QrLevel::Study, &id, &opts).unwrap_err();
        assert!(err.contains("FOO"), "{err}");

        // No level at all: the hint, with a note.
        let q = qido_query(
            InfoModel::StudyRoot,
            QrLevel::Series,
            &InMemDicomObject::new_empty(),
            &opts,
        )
        .unwrap();
        assert_eq!(q.resource, "series");
        assert!(!q.notes.is_empty());
    }

    #[test]
    fn sequence_keys_become_dotted_paths_and_private_tags_hex() {
        let mut id = InMemDicomObject::new_empty();
        put(&mut id, tags::QUERY_RETRIEVE_LEVEL, VR::CS, "STUDY");
        let mut item = InMemDicomObject::new_empty();
        put(&mut item, tags::CODE_VALUE, VR::SH, "XYZ");
        put(&mut item, tags::CODE_MEANING, VR::LO, "");
        id.put(DataElement::new(
            tags::PROCEDURE_CODE_SEQUENCE,
            VR::SQ,
            Value::Sequence(DataSetSequence::from(vec![item])),
        ));
        id.put(DataElement::new(
            tags::REFERENCED_STUDY_SEQUENCE,
            VR::SQ,
            Value::Sequence(DataSetSequence::from(Vec::<InMemDicomObject>::new())),
        ));
        put(&mut id, Tag(0x0009, 0x1001), VR::LO, "x");
        let q = qido_query(
            InfoModel::StudyRoot,
            QrLevel::Study,
            &id,
            &QidoOptions::default(),
        )
        .unwrap();
        assert_eq!(param(&q, "ProcedureCodeSequence.CodeValue"), ["XYZ"]);
        assert_eq!(param(&q, "00091001"), ["x"]);
        let include = param(&q, "includefield");
        assert!(include.contains(&"ProcedureCodeSequence.CodeMeaning"));
        assert!(include.contains(&"ReferencedStudySequence"));
    }

    #[test]
    fn web_only_options_are_appended() {
        let id = app_default(QrLevel::Study);
        let opts = QidoOptions {
            limit: Some(10),
            offset: Some(20),
            fuzzy: true,
            include_all: true,
        };
        let q = qido_query(InfoModel::StudyRoot, QrLevel::Study, &id, &opts).unwrap();
        assert_eq!(param(&q, "includefield"), ["all"]);
        assert_eq!(param(&q, "fuzzymatching"), ["true"]);
        assert_eq!(param(&q, "limit"), ["10"]);
        assert_eq!(param(&q, "offset"), ["20"]);
    }

    #[test]
    fn the_target_encodes_delimiters_and_keeps_matching_characters() {
        let q = QidoQuery {
            resource: "studies".to_owned(),
            params: vec![
                ("PatientName".to_owned(), "Doe^J*".to_owned()),
                ("StudyDescription".to_owned(), "a b&c=d+é".to_owned()),
                ("StudyDate".to_owned(), "20240101-".to_owned()),
            ],
            notes: Vec::new(),
        };
        assert_eq!(
            q.target(),
            "studies?PatientName=Doe^J*&StudyDescription=a%20b%26c%3Dd%2B%C3%A9\
             &StudyDate=20240101-"
        );
        let bare = QidoQuery {
            params: Vec::new(),
            ..q
        };
        assert_eq!(bare.target(), "studies");
    }
}
