//! A stored query (plan-83 §7.1): one self-contained, versioned JSON document
//! holding everything the query tab needs to run it again: the identifier,
//! model and level, relative date presets, command options and the DICOMweb
//! options. Not the connection and not the results: a query is a test case
//! that runs against any archive.
//!
//! The identifier is DICOM JSON (PS3.18 F) written by this module rather than
//! `dicom_json`, because a query may be wrong on purpose and has to survive a
//! round trip unchanged: DS and IS values are written as strings (a malformed
//! number stays as typed), and loading is lenient: an element that does not
//! read is left out with a warning, the rest loads.

use std::collections::BTreeMap;

use dicom_core::header::Header;
use dicom_core::value::{DataSetSequence, PrimitiveValue, Value as DicomValue};
use dicom_core::{DataElement, Tag, VR};
use dicom_dictionary_std::tags;
use dicom_object::InMemDicomObject;
use dicom_object::mem::InMemElement;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{DatePreset, InfoModel, QidoOptions, QrLevel};
use crate::dicomhelper::dicom_edit::{NumberBase, is_binary_vr, parse_value};

/// The `format` field of every query document.
pub const QUERY_FORMAT: &str = "dicom-browser-query";
/// The version this build writes, and the highest it reads.
pub const QUERY_VERSION: u32 = 1;

/// A query as the tab holds it.
#[derive(Debug, Clone)]
pub struct StoredQuery {
    pub name: String,
    pub description: String,
    pub model: InfoModel,
    pub level: QrLevel,
    /// As edited: a preset key holds its last resolved value, a fallback for
    /// tools that do not know the presets.
    pub identifier: InMemDicomObject,
    /// Top-level date keys that are resolved relative to the day they run.
    pub presets: Vec<(Tag, DatePreset)>,
    pub priority: u16,
    pub sop_class: Option<String>,
    pub qido: QidoOptions,
    /// A QIDO-RS request typed by hand (the tab's "detached" state).
    pub qido_override: Option<String>,
    /// RFC 3339 times; `None` until first saved.
    pub created: Option<String>,
    pub modified: Option<String>,
}

impl StoredQuery {
    pub fn new(model: InfoModel, level: QrLevel, identifier: InMemDicomObject) -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            model,
            level,
            identifier,
            presets: Vec::new(),
            priority: 0,
            sop_class: None,
            qido: QidoOptions::default(),
            qido_override: None,
            created: None,
            modified: None,
        }
    }

    /// The document, pretty-printed.
    pub fn to_json(&self) -> String {
        let wire = Wire {
            format: QUERY_FORMAT.to_owned(),
            version: QUERY_VERSION,
            name: self.name.clone(),
            description: self.description.clone(),
            model: model_key(self.model).to_owned(),
            level: self.level.code().to_owned(),
            identifier: identifier_to_json(&self.identifier),
            ranges: self
                .presets
                .iter()
                .map(|(t, p)| {
                    (
                        tag_key(*t),
                        WireRange {
                            preset: p.key().to_owned(),
                        },
                    )
                })
                .collect(),
            command: WireCommand {
                priority: self.priority,
                sop_class: self.sop_class.clone(),
            },
            dicomweb: WireWeb {
                query_string_override: self.qido_override.clone(),
                limit: self.qido.limit,
                offset: self.qido.offset,
                fuzzymatching: self.qido.fuzzy,
                include_all: self.qido.include_all,
            },
            created: self.created.clone(),
            modified: self.modified.clone(),
        };
        serde_json::to_string_pretty(&wire).unwrap_or_default()
    }

    /// Everything a run depends on, for "differs from the stored version":
    /// the document without its name, description and times.
    pub fn fingerprint(&self) -> String {
        let mut q = self.clone();
        q.name.clear();
        q.description.clear();
        q.created = None;
        q.modified = None;
        q.to_json()
    }
}

/// Read a query document, or a bare DICOM JSON identifier from another tool
/// (Study Root, its QueryRetrieveLevel or STUDY). The warnings name what did
/// not load; `Err` only when nothing can: not JSON, another format, or a
/// newer version.
pub fn parse_query(text: &str) -> Result<(StoredQuery, Vec<String>), String> {
    let value: Value =
        serde_json::from_str(text).map_err(|e| format!("Not a JSON document: {e}"))?;
    let Value::Object(map) = &value else {
        return Err("Not a query: the document is not a JSON object".to_owned());
    };
    let mut warnings = Vec::new();
    let Some(format) = map.get("format") else {
        // A bare identifier: every key a tag.
        if map.keys().all(|k| parse_tag_key(k).is_some()) {
            let identifier = identifier_from_json(&value, "", &mut warnings);
            let level = identifier
                .get(tags::QUERY_RETRIEVE_LEVEL)
                .and_then(|e| e.to_str().ok())
                .and_then(|s| QrLevel::from_code(&s))
                .filter(|l| l.valid_in(InfoModel::StudyRoot))
                .unwrap_or(QrLevel::Study);
            return Ok((
                StoredQuery::new(InfoModel::StudyRoot, level, identifier),
                warnings,
            ));
        }
        return Err("Not a query: no `format` field".to_owned());
    };
    if format.as_str() != Some(QUERY_FORMAT) {
        return Err(format!("Not a query document: format {format}"));
    }
    let wire: Wire =
        serde_json::from_value(value.clone()).map_err(|e| format!("Not a valid query: {e}"))?;
    if wire.version > QUERY_VERSION {
        return Err(format!(
            "The query was written by a newer version (format version {}; this one reads {})",
            wire.version, QUERY_VERSION
        ));
    }
    let model = match wire.model.as_str() {
        "PatientRoot" => InfoModel::PatientRoot,
        "StudyRoot" => InfoModel::StudyRoot,
        other => {
            warnings.push(format!("Unknown model `{other}`: Study Root is used"));
            InfoModel::StudyRoot
        }
    };
    let level = match QrLevel::from_code(&wire.level) {
        Some(l) if l.valid_in(model) => l,
        _ => {
            warnings.push(format!(
                "Level `{}` is not one of {}: STUDY is used",
                wire.level,
                model.label()
            ));
            QrLevel::Study
        }
    };
    let identifier = identifier_from_json(&wire.identifier, "", &mut warnings);
    let mut presets = Vec::new();
    for (key, range) in &wire.ranges {
        match (parse_tag_key(key), DatePreset::from_key(&range.preset)) {
            (Some(tag), Some(p)) => presets.push((tag, p)),
            _ => warnings.push(format!("Range {key}: unknown preset `{}`", range.preset)),
        }
    }
    Ok((
        StoredQuery {
            name: wire.name,
            description: wire.description,
            model,
            level,
            identifier,
            presets,
            priority: wire.command.priority,
            sop_class: wire.command.sop_class,
            qido: QidoOptions {
                limit: wire.dicomweb.limit,
                offset: wire.dicomweb.offset,
                fuzzy: wire.dicomweb.fuzzymatching,
                include_all: wire.dicomweb.include_all,
            },
            qido_override: wire.dicomweb.query_string_override,
            created: wire.created,
            modified: wire.modified,
        },
        warnings,
    ))
}

// ── Wire form ──

#[derive(Serialize, Deserialize)]
struct Wire {
    format: String,
    version: u32,
    #[serde(default)]
    name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    level: String,
    #[serde(default)]
    identifier: Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ranges: BTreeMap<String, WireRange>,
    #[serde(default)]
    command: WireCommand,
    #[serde(default)]
    dicomweb: WireWeb,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modified: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct WireRange {
    preset: String,
}

#[derive(Serialize, Deserialize, Default)]
struct WireCommand {
    #[serde(default)]
    priority: u16,
    #[serde(default)]
    sop_class: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct WireWeb {
    #[serde(default)]
    query_string_override: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    offset: Option<u32>,
    #[serde(default)]
    fuzzymatching: bool,
    #[serde(default)]
    include_all: bool,
}

fn model_key(model: InfoModel) -> &'static str {
    match model {
        InfoModel::PatientRoot => "PatientRoot",
        InfoModel::StudyRoot => "StudyRoot",
    }
}

// ── Identifier ⇄ DICOM JSON ──

/// The identifier as a DICOM JSON object. Text values are strings (DS and IS
/// too, so a malformed number stays as typed), an empty value is `null`,
/// binary values are `InlineBinary`.
pub fn identifier_to_json(obj: &InMemDicomObject) -> Value {
    let mut map = Map::new();
    for elem in obj.iter() {
        map.insert(tag_key(elem.tag()), element_to_json(elem));
    }
    Value::Object(map)
}

fn element_to_json(elem: &InMemElement) -> Value {
    let vr = elem.vr();
    let mut m = Map::new();
    m.insert("vr".to_owned(), Value::String(vr.to_string().to_owned()));
    match elem.value() {
        DicomValue::Sequence(seq) => {
            if !seq.items().is_empty() {
                let items = seq.items().iter().map(identifier_to_json).collect();
                m.insert("Value".to_owned(), Value::Array(items));
            }
        }
        DicomValue::Primitive(PrimitiveValue::Empty) => {}
        DicomValue::Primitive(pv) if is_binary_vr(vr) => {
            m.insert(
                "InlineBinary".to_owned(),
                Value::String(base64_encode(&le_bytes(pv))),
            );
        }
        DicomValue::Primitive(pv) => {
            let values = pv.to_multi_str();
            let json = values
                .iter()
                .map(|s| {
                    let s = s.trim_end_matches('\0');
                    if s.is_empty() {
                        Value::Null
                    } else if vr == VR::PN {
                        serde_json::json!({ "Alphabetic": s })
                    } else if is_number_vr(vr) {
                        s.trim()
                            .parse::<serde_json::Number>()
                            .map_or_else(|_| Value::String(s.to_owned()), Value::Number)
                    } else {
                        Value::String(s.to_owned())
                    }
                })
                .collect();
            m.insert("Value".to_owned(), Value::Array(json));
        }
        DicomValue::PixelSequence(_) => {}
    }
    Value::Object(m)
}

/// Read a DICOM JSON object leniently. `path` prefixes the warnings of a
/// nested item.
pub fn identifier_from_json(
    value: &Value,
    path: &str,
    warnings: &mut Vec<String>,
) -> InMemDicomObject {
    let mut obj = InMemDicomObject::new_empty();
    let Value::Object(map) = value else {
        if !value.is_null() {
            warnings.push(format!("{path}identifier: not a JSON object"));
        }
        return obj;
    };
    for (key, v) in map {
        let Some(tag) = parse_tag_key(key) else {
            warnings.push(format!("{path}{key}: not a tag, left out"));
            continue;
        };
        match element_from_json(tag, v, &format!("{path}{key}"), warnings) {
            Ok(elem) => {
                obj.put(elem);
            }
            Err(e) => warnings.push(format!("{path}{key}: {e}, left out")),
        }
    }
    obj
}

fn element_from_json(
    tag: Tag,
    v: &Value,
    path: &str,
    warnings: &mut Vec<String>,
) -> Result<InMemElement, String> {
    let vr_text = v.get("vr").and_then(Value::as_str).ok_or("no VR")?;
    let vr: VR = vr_text
        .parse()
        .map_err(|_| format!("unknown VR `{vr_text}`"))?;
    if vr == VR::SQ {
        let items = match v.get("Value") {
            Some(Value::Array(items)) => items
                .iter()
                .enumerate()
                .map(|(i, item)| identifier_from_json(item, &format!("{path}[{i}]."), warnings))
                .collect(),
            _ => Vec::new(),
        };
        return Ok(DataElement::new(
            tag,
            VR::SQ,
            DicomValue::Sequence(DataSetSequence::from(items)),
        ));
    }
    if let Some(b64) = v.get("InlineBinary") {
        let bytes = b64
            .as_str()
            .and_then(base64_decode)
            .ok_or("InlineBinary is not base64")?;
        return Ok(DataElement::new(tag, vr, from_le_bytes(vr, &bytes)?));
    }
    if v.get("BulkDataURI").is_some() {
        return Err("a BulkDataURI value cannot be loaded".to_owned());
    }
    let texts: Vec<String> = match v.get("Value") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values.iter().map(json_text).collect::<Result<_, _>>()?,
        Some(_) => return Err("`Value` is not an array".to_owned()),
    };
    let value = parse_value(vr, &texts.join("\\"), NumberBase::Dec)?;
    Ok(DataElement::new(tag, vr, value))
}

/// One value of a `Value` array as text: a string, a number, a PN object's
/// components, or `null` for an empty value.
fn json_text(v: &Value) -> Result<String, String> {
    Ok(match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Object(pn) => {
            let part = |k: &str| pn.get(k).and_then(Value::as_str).unwrap_or("");
            let parts = [part("Alphabetic"), part("Ideographic"), part("Phonetic")];
            let n = parts
                .iter()
                .rposition(|p| !p.is_empty())
                .map_or(1, |i| i + 1);
            parts[..n].join("=")
        }
        other => return Err(format!("unexpected value {other}")),
    })
}

fn is_number_vr(vr: VR) -> bool {
    matches!(
        vr,
        VR::US | VR::SS | VR::UL | VR::SL | VR::UV | VR::SV | VR::FL | VR::FD
    )
}

fn le_bytes(pv: &PrimitiveValue) -> Vec<u8> {
    match pv {
        PrimitiveValue::U8(v) => v.to_vec(),
        PrimitiveValue::U16(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        PrimitiveValue::I16(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        PrimitiveValue::U32(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        PrimitiveValue::I32(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        PrimitiveValue::U64(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        PrimitiveValue::I64(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        PrimitiveValue::F32(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        PrimitiveValue::F64(v) => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
        other => other.to_bytes().into_owned(),
    }
}

fn from_le_bytes(vr: VR, b: &[u8]) -> Result<PrimitiveValue, String> {
    fn chunks<const N: usize, T>(b: &[u8], f: fn([u8; N]) -> T) -> Result<Vec<T>, String> {
        if !b.len().is_multiple_of(N) {
            return Err(format!("{} byte(s) is not a multiple of {N}", b.len()));
        }
        Ok(b.chunks_exact(N)
            .map(|c| f(c.try_into().expect("exact chunk")))
            .collect())
    }
    Ok(match vr {
        VR::OW => PrimitiveValue::U16(chunks(b, u16::from_le_bytes)?.into()),
        VR::OL => PrimitiveValue::U32(chunks(b, u32::from_le_bytes)?.into()),
        VR::OV => PrimitiveValue::U64(chunks(b, u64::from_le_bytes)?.into()),
        VR::OF => PrimitiveValue::F32(chunks(b, f32::from_le_bytes)?.into()),
        VR::OD => PrimitiveValue::F64(chunks(b, f64::from_le_bytes)?.into()),
        _ => PrimitiveValue::U8(b.to_vec().into()),
    })
}

fn tag_key(Tag(g, e): Tag) -> String {
    format!("{g:04X}{e:04X}")
}

fn parse_tag_key(key: &str) -> Option<Tag> {
    if key.len() != 8 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let g = u16::from_str_radix(&key[..4], 16).ok()?;
    let e = u16::from_str_radix(&key[4..], 16).ok()?;
    Some(Tag(g, e))
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, &b)| acc | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .map(|b| B64.iter().position(|&c| c == b).map(|p| p as u8))
        .collect::<Option<_>>()?;
    if digits.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(digits.len() * 3 / 4);
    for chunk in digits.chunks(4) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, &d)| acc | (u32::from(d) << (18 - 6 * i)));
        for i in 0..chunk.len() - 1 {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seq(tag: Tag, items: Vec<InMemDicomObject>) -> InMemElement {
        DataElement::new(tag, VR::SQ, DicomValue::Sequence(items.into()))
    }

    /// Every element's VR and text, nested items included: what the editor
    /// shows and sends.
    fn canonical(obj: &InMemDicomObject) -> Vec<String> {
        let mut out = Vec::new();
        for e in obj.iter() {
            match e.value() {
                DicomValue::Sequence(s) => {
                    out.push(format!("{} SQ {}", e.tag(), s.items().len()));
                    for (i, item) in s.items().iter().enumerate() {
                        out.extend(canonical(item).into_iter().map(|l| format!("  [{i}] {l}")));
                    }
                }
                DicomValue::Primitive(pv) => {
                    out.push(format!("{} {} {:?}", e.tag(), e.vr(), pv.to_multi_str()))
                }
                DicomValue::PixelSequence(_) => {}
            }
        }
        out
    }

    fn put(obj: &mut InMemDicomObject, tag: Tag, vr: VR, text: &str) {
        obj.put(DataElement::new(
            tag,
            vr,
            parse_value(vr, text, NumberBase::Dec).unwrap(),
        ));
    }

    /// The §7.4 round trip: a nested sequence, an empty value, `""` matching,
    /// a private tag, an invalid DA and DS, binary, and no QueryRetrieveLevel.
    fn awkward() -> StoredQuery {
        let mut id = InMemDicomObject::new_empty();
        put(&mut id, tags::PATIENT_NAME, VR::PN, "Doe^J*\\Roe");
        put(&mut id, tags::PATIENT_ID, VR::LO, "");
        put(&mut id, tags::ACCESSION_NUMBER, VR::SH, "\"\"");
        put(&mut id, tags::STUDY_DATE, VR::DA, "20240231");
        put(&mut id, tags::PATIENT_WEIGHT, VR::DS, "7O.5");
        put(&mut id, tags::NUMBER_OF_STUDY_RELATED_SERIES, VR::IS, "");
        put(&mut id, Tag(0x0009, 0x1010), VR::LO, "private");
        put(&mut id, Tag(0x0009, 0x1011), VR::US, "1\\65535");
        put(&mut id, Tag(0x0009, 0x1012), VR::OB, "1\\2\\3\\4\\5");
        put(&mut id, Tag(0x0009, 0x1013), VR::AT, "00100010");
        let mut inner = InMemDicomObject::new_empty();
        put(&mut inner, tags::CODE_VALUE, VR::SH, "XYZ");
        let mut item = InMemDicomObject::new_empty();
        put(&mut item, tags::REFERENCED_SOP_INSTANCE_UID, VR::UI, "1.2*");
        item.put(seq(tags::PURPOSE_OF_REFERENCE_CODE_SEQUENCE, vec![inner]));
        id.put(seq(
            tags::REFERENCED_STUDY_SEQUENCE,
            vec![item, InMemDicomObject::new_empty()],
        ));
        id.put(seq(tags::REFERENCED_PATIENT_SEQUENCE, Vec::new()));
        let mut q = StoredQuery::new(InfoModel::PatientRoot, QrLevel::Series, id);
        q.name = "Night shift, broken".to_owned();
        q.description = "keeps everything".to_owned();
        q.presets.push((tags::STUDY_DATE, DatePreset::Last7Days));
        q.priority = 2;
        q.sop_class = Some("1.2.3.4".to_owned());
        q.qido = QidoOptions {
            limit: Some(5),
            offset: None,
            fuzzy: true,
            include_all: false,
        };
        q.qido_override = Some("studies?Foo=1".to_owned());
        q
    }

    #[test]
    fn a_query_survives_a_round_trip_unchanged() {
        let q = awkward();
        let (back, warnings) = parse_query(&q.to_json()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(canonical(&back.identifier), canonical(&q.identifier));
        assert!(back.identifier.get(tags::QUERY_RETRIEVE_LEVEL).is_none());
        assert_eq!(back.to_json(), q.to_json());
        assert_eq!(back.presets, [(tags::STUDY_DATE, DatePreset::Last7Days)]);
        assert_eq!(back.model, InfoModel::PatientRoot);
        assert_eq!(back.level, QrLevel::Series);
    }

    #[test]
    fn the_identifier_is_dicom_json() {
        let json: Value = serde_json::from_str(&awkward().to_json()).unwrap();
        let id = &json["identifier"];
        assert_eq!(id["00100010"]["Value"][0]["Alphabetic"], "Doe^J*");
        assert_eq!(id["00100020"], serde_json::json!({ "vr": "LO" }));
        assert_eq!(id["00101030"]["Value"][0], "7O.5");
        assert_eq!(id["00091011"]["Value"], serde_json::json!([1, 65535]));
        assert_eq!(id["00091012"]["InlineBinary"], "AQIDBAU=");
        assert_eq!(json["format"], QUERY_FORMAT);
        assert_eq!(json["version"], QUERY_VERSION);
    }

    #[test]
    fn a_newer_version_is_refused_and_unknown_fields_are_ignored() {
        let mut json: Value = serde_json::from_str(&awkward().to_json()).unwrap();
        json["negotiation"] = serde_json::json!({ "relational": true });
        json["something_new"] = serde_json::json!(42);
        assert!(parse_query(&json.to_string()).is_ok());
        json["version"] = serde_json::json!(QUERY_VERSION + 1);
        let err = parse_query(&json.to_string()).unwrap_err();
        assert!(err.contains("newer"), "{err}");
        assert!(parse_query(r#"{"format":"other"}"#).is_err());
        assert!(parse_query("not json").is_err());
    }

    #[test]
    fn a_corrupt_element_is_left_out_with_a_warning() {
        let mut json: Value = serde_json::from_str(&awkward().to_json()).unwrap();
        json["identifier"]["00080050"] = serde_json::json!({ "vr": "XX", "Value": ["1"] });
        json["identifier"]["0009101"] = serde_json::json!({ "vr": "LO" });
        json["identifier"]["00091011"] = serde_json::json!({ "vr": "US", "Value": ["many"] });
        let (q, warnings) = parse_query(&json.to_string()).unwrap();
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert!(q.identifier.get(tags::ACCESSION_NUMBER).is_none());
        assert!(
            q.identifier.get(tags::PATIENT_NAME).is_some(),
            "the rest loads"
        );
    }

    #[test]
    fn a_bare_dicom_json_identifier_loads_as_study_root() {
        let text = r#"{"00080052":{"vr":"CS","Value":["SERIES"]},
                       "0020000E":{"vr":"UI"}}"#;
        let (q, warnings) = parse_query(text).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(q.model, InfoModel::StudyRoot);
        assert_eq!(q.level, QrLevel::Series);
        assert!(q.identifier.get(tags::SERIES_INSTANCE_UID).is_some());
    }

    #[test]
    fn the_fingerprint_ignores_name_and_times() {
        let a = awkward();
        let mut b = a.clone();
        b.name = "renamed".to_owned();
        b.modified = Some("2026-01-01T00:00:00Z".to_owned());
        assert_eq!(a.fingerprint(), b.fingerprint());
        b.priority = 1;
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn base64_round_trips() {
        for n in 0..10 {
            let data: Vec<u8> = (0..n).map(|i| (i * 37) as u8).collect();
            assert_eq!(base64_decode(&base64_encode(&data)).unwrap(), data);
        }
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"M"), "TQ==");
    }
}
