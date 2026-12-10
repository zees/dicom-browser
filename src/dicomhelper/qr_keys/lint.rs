//! Non-blocking warnings about a C-FIND identifier (plan-83 §3).
//!
//! Every lint names the element it is about. None stops a query from being
//! sent: the editor exists to send wrong queries on purpose (D3).

use super::matching::{
    MatchKind, check_value, element_match_kind, has_non_ascii, validate_temporal, wildcard_allowed,
};
use super::tables::{KeyKind, is_control_key, key_spec};
use super::{InfoModel, QrLevel};
use crate::dicomhelper::dicom_edit::dictionary_keyword;
use dicom_core::header::Header;
use dicom_core::value::Value;
use dicom_core::{Tag, VR};
use dicom_dictionary_std::tags;
use dicom_object::InMemDicomObject;

/// What a query is linted against: the model it is sent under, the level to
/// assume when QueryRetrieveLevel does not name one, and the extended
/// negotiation options in effect (plan-83 §9, out of scope for now: both
/// `false` in the app).
#[derive(Debug, Clone, Copy)]
pub struct LintContext {
    pub model: InfoModel,
    pub level_hint: Option<QrLevel>,
    /// Relational queries: keys below the query level are allowed.
    pub relational: bool,
    /// Combined date-time matching: a date and a time range are one range.
    pub combined_datetime: bool,
}

impl LintContext {
    pub fn new(model: InfoModel, level_hint: Option<QrLevel>) -> Self {
        Self {
            model,
            level_hint,
            relational: false,
            combined_datetime: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintKind {
    LevelMissing,
    LevelMultiValued,
    LevelInvalid,
    /// PATIENT level in Study Root.
    LevelNotInModel,
    ParentKeyMissing,
    /// A parent level's unique key with universal or empty-value matching.
    ParentKeyEmpty,
    /// A parent level's unique key with wildcard or range matching, or a list
    /// on a non-UID key: hierarchical queries need one entity per level.
    ParentKeyNotSingle,
    /// The query level's own unique key is not in the identifier.
    OwnKeyMissing,
    /// A key from a level below the query level (needs relational queries).
    KeyBelowLevel,
    /// A non-unique key from a level above the query level.
    KeyAboveLevel,
    /// A key the model's tables do not list (private, or simply unknown):
    /// optional at best, the SCP may ignore it.
    NotInTable,
    RangeNotAllowed,
    WildcardNotAllowed,
    /// A multi-valued key that is not a UID: no list matching is defined.
    ListNotAllowed,
    /// A date/time value or range that does not parse.
    MalformedValue,
    ValueTooLong,
    BadCharacters,
    /// A sequence matching key with more than one item.
    SequenceItems,
    /// Non-ASCII text without SpecificCharacterSet.
    CharsetMissing,
    /// A date and its time both constrained without combined date-time
    /// matching: the SCP matches them independently.
    DateTimeIndependent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lint {
    /// The top-level element the lint is about; `None` for the identifier as
    /// a whole (a missing QueryRetrieveLevel names that tag).
    pub tag: Option<Tag>,
    pub kind: LintKind,
    pub message: String,
}

/// Date keys and the time key a range on them pairs with (PS3.4 C.2.2.2.5.1).
const DATE_TIME_PAIRS: &[(Tag, Tag)] = &[
    (tags::STUDY_DATE, tags::STUDY_TIME),
    (tags::SERIES_DATE, tags::SERIES_TIME),
    (tags::CONTENT_DATE, tags::CONTENT_TIME),
    (tags::ACQUISITION_DATE, tags::ACQUISITION_TIME),
    (tags::INSTANCE_CREATION_DATE, tags::INSTANCE_CREATION_TIME),
    (tags::PATIENT_BIRTH_DATE, tags::PATIENT_BIRTH_TIME),
    (tags::STRUCTURE_SET_DATE, tags::STRUCTURE_SET_TIME),
    (tags::RT_PLAN_DATE, tags::RT_PLAN_TIME),
    (
        tags::PERFORMED_PROCEDURE_STEP_START_DATE,
        tags::PERFORMED_PROCEDURE_STEP_START_TIME,
    ),
];

/// The time key a date key pairs with for date-time range matching.
pub fn paired_time(date: Tag) -> Option<Tag> {
    DATE_TIME_PAIRS
        .iter()
        .find(|(d, _)| *d == date)
        .map(|(_, t)| *t)
}

fn name(tag: Tag) -> String {
    match dictionary_keyword(tag) {
        Some(kw) => format!("{kw} {tag}"),
        None => tag.to_string(),
    }
}

fn str_value(obj: &InMemDicomObject, tag: Tag) -> Option<String> {
    match obj.get(tag)?.value() {
        Value::Primitive(pv) => Some(pv.to_str().into_owned()),
        _ => None,
    }
}

/// Every lint for `obj` under `ctx`, in a stable order: the level first,
/// then the hierarchy, then element by element in tag order.
pub fn lint(ctx: &LintContext, obj: &InMemDicomObject) -> Vec<Lint> {
    let mut out = Vec::new();
    let mut push = |tag: Option<Tag>, kind, message: String| out.push(Lint { tag, kind, message });

    // ── QueryRetrieveLevel ──
    let qrl = tags::QUERY_RETRIEVE_LEVEL;
    let level = match obj.get(qrl).map(|e| e.value()) {
        None => {
            push(
                Some(qrl),
                LintKind::LevelMissing,
                "QueryRetrieveLevel (0008,0052) is missing: the SCP cannot know the level"
                    .to_owned(),
            );
            ctx.level_hint
        }
        Some(Value::Primitive(pv)) if pv.multiplicity() > 1 => {
            push(
                Some(qrl),
                LintKind::LevelMultiValued,
                format!(
                    "QueryRetrieveLevel has {} values; it takes one",
                    pv.multiplicity()
                ),
            );
            ctx.level_hint
        }
        Some(Value::Primitive(pv)) => {
            let text = pv.to_str();
            let parsed = QrLevel::from_code(&text);
            if parsed.is_none() {
                push(
                    Some(qrl),
                    LintKind::LevelInvalid,
                    format!(
                        "QueryRetrieveLevel `{}` is not PATIENT, STUDY, SERIES or IMAGE",
                        text.trim()
                    ),
                );
            }
            parsed.or(ctx.level_hint)
        }
        Some(_) => {
            push(
                Some(qrl),
                LintKind::LevelInvalid,
                "QueryRetrieveLevel is not a text value".to_owned(),
            );
            ctx.level_hint
        }
    };
    let level = level.filter(|l| {
        let ok = l.valid_in(ctx.model);
        if !ok {
            push(
                Some(qrl),
                LintKind::LevelNotInModel,
                format!("{} has no {} level", ctx.model.label(), l.code()),
            );
        }
        ok
    });

    // ── Hierarchy: the unique keys of the levels above, and our own ──
    if let Some(level) = level {
        for parent in level.parents(ctx.model) {
            let Some(key) = parent.unique_key(ctx.model) else {
                continue;
            };
            let Some(elem) = obj.get(key) else {
                push(
                    Some(key),
                    LintKind::ParentKeyMissing,
                    format!(
                        "{} is missing: a {} query must name its {} by its unique key",
                        name(key),
                        level.code(),
                        parent.code()
                    ),
                );
                continue;
            };
            match element_match_kind(elem) {
                MatchKind::Single => {}
                MatchKind::List if elem.vr() == VR::UI => {}
                MatchKind::Universal | MatchKind::EmptyValue => push(
                    Some(key),
                    LintKind::ParentKeyEmpty,
                    format!(
                        "{} is empty: a {} query needs the {} it searches in",
                        name(key),
                        level.code(),
                        parent.code()
                    ),
                ),
                kind => push(
                    Some(key),
                    LintKind::ParentKeyNotSingle,
                    format!(
                        "{} uses {} matching: above the query level only a single value \
                         (or a UID list) is allowed",
                        name(key),
                        kind.label()
                    ),
                ),
            }
        }
        if let Some(own) = level.unique_key(ctx.model)
            && obj.get(own).is_none()
        {
            push(
                Some(own),
                LintKind::OwnKeyMissing,
                format!(
                    "{} is missing: the {} level's unique key should be asked for",
                    name(own),
                    level.code()
                ),
            );
        }
    }

    // ── Element by element ──
    let charset_given = obj.get(tags::SPECIFIC_CHARACTER_SET).is_some();
    for elem in obj.iter() {
        let tag = elem.tag();
        if !is_control_key(tag) {
            match key_spec(ctx.model, tag) {
                None => push(
                    Some(tag),
                    LintKind::NotInTable,
                    if tag.group() % 2 == 1 {
                        format!("{} is a private key: the SCP may ignore it", name(tag))
                    } else {
                        format!(
                            "{} is not in the {} key tables: the SCP may ignore it",
                            name(tag),
                            ctx.model.label()
                        )
                    },
                ),
                Some((key_level, kind)) => {
                    if let Some(level) = level
                        && !ctx.relational
                    {
                        if key_level > level {
                            push(
                                Some(tag),
                                LintKind::KeyBelowLevel,
                                format!(
                                    "{} is a {} key, below this {} query: it needs \
                                     relational queries",
                                    name(tag),
                                    key_level.code(),
                                    level.code()
                                ),
                            );
                        } else if key_level < level && kind != KeyKind::Unique {
                            push(
                                Some(tag),
                                LintKind::KeyAboveLevel,
                                format!(
                                    "{} is a {} key: above the query level only unique \
                                     keys are allowed in a hierarchical query",
                                    name(tag),
                                    key_level.code()
                                ),
                            );
                        }
                    }
                }
            }
        }

        let vr = elem.vr();
        let mk = element_match_kind(elem);
        if let Value::Sequence(seq) = elem.value() {
            if seq.items().len() > 1 {
                push(
                    Some(tag),
                    LintKind::SequenceItems,
                    format!(
                        "{} has {} items: a sequence matching key takes at most one",
                        name(tag),
                        seq.items().len()
                    ),
                );
            }
            continue;
        }
        let Some(value) = str_value(obj, tag) else {
            continue;
        };
        let temporal = matches!(vr, VR::DA | VR::TM | VR::DT);
        match mk {
            MatchKind::Range if !temporal => push(
                Some(tag),
                LintKind::RangeNotAllowed,
                format!(
                    "{}: range matching is only defined for dates and times",
                    name(tag)
                ),
            ),
            MatchKind::Wildcard if !wildcard_allowed(vr) => push(
                Some(tag),
                LintKind::WildcardNotAllowed,
                format!("{}: wildcards are not allowed in a {vr} key", name(tag)),
            ),
            MatchKind::List if vr != VR::UI => push(
                Some(tag),
                LintKind::ListNotAllowed,
                format!(
                    "{} has several values: list matching is only defined for UIDs",
                    name(tag)
                ),
            ),
            _ => {}
        }
        if temporal {
            if let Err(e) = validate_temporal(vr, &value) {
                push(
                    Some(tag),
                    LintKind::MalformedValue,
                    format!("{}: {e}", name(tag)),
                );
            }
        } else {
            for (kind, problem) in check_value(vr, &value) {
                push(Some(tag), kind, format!("{}: {problem}", name(tag)));
            }
        }
    }

    if !charset_given && has_non_ascii(obj) {
        push(
            Some(tags::SPECIFIC_CHARACTER_SET),
            LintKind::CharsetMissing,
            "non-ASCII text without SpecificCharacterSet (0008,0005): the SCP will read it \
             as ASCII"
                .to_owned(),
        );
    }

    // ── Date + time pairs ──
    if !ctx.combined_datetime {
        for &(date, time) in DATE_TIME_PAIRS {
            let (Some(d), Some(t)) = (obj.get(date), obj.get(time)) else {
                continue;
            };
            let (dk, tk) = (element_match_kind(d), element_match_kind(t));
            let constrained = |k| !matches!(k, MatchKind::Universal);
            if constrained(dk)
                && constrained(tk)
                && (dk == MatchKind::Range || tk == MatchKind::Range)
            {
                push(
                    Some(date),
                    LintKind::DateTimeIndependent,
                    format!(
                        "{} and {} are matched independently without combined date-time \
                         matching: a time range applies to every day of the date range",
                        name(date),
                        name(time)
                    ),
                );
            }
        }
    }

    out
}
