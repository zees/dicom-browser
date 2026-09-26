//! DICOM JSON + bulk data instance transfer (plan-49).
//!
//! The PS3.18 *metadata + bulk data* representation: the attributes travel as
//! `application/dicom+json`, and every large binary value (pixel data above
//! all) as a separate resource or multipart part named by a `BulkDataURI`.
//!
//! `dicom-json` is the attribute codec. Everything around it is here: finding
//! and filling bulk data, the multipart framing on store, and the file meta
//! group, which JSON does not carry. Nothing in this module touches HTTP, so the
//! STOW encoder and the retrieve assembler can be tested against each other.

use std::borrow::Cow;

use bytes::Bytes;
use dicom_core::ops::{AttributeSelector, AttributeSelectorStep};
use dicom_core::value::{DataSetSequence, PixelFragmentSequence, Value as DicomValue};
use dicom_core::{DataDictionary, DataElement, PrimitiveValue, Tag, VR};
use dicom_dictionary_std::{StandardDataDictionary, uids};
use dicom_object::meta::FileMetaTableBuilder;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use log::{debug, warn};
use serde_json::{Map, Value};

use super::json::{bare_media_type, media_type_param};

const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const TAG_FLOAT_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0008);
const TAG_DOUBLE_FLOAT_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0009);
const TAG_NUMBER_OF_FRAMES: Tag = Tag(0x0028, 0x0008);

/// Binary values larger than this go out as a bulk part on store; smaller
/// ones stay inline (`InlineBinary`).
const STOW_INLINE_LIMIT: usize = 4 * 1024;

const OCTET_STREAM: &str = "application/octet-stream";
const EXPLICIT_VR_BIG_ENDIAN: &str = "1.2.840.10008.1.2.2";

/// Transfer syntaxes whose pixel data is native, not encapsulated.
const NATIVE_TRANSFER_SYNTAXES: &[&str] = &[
    "1.2.840.10008.1.2",
    uids::EXPLICIT_VR_LITTLE_ENDIAN,
    "1.2.840.10008.1.2.1.99",
    EXPLICIT_VR_BIG_ENDIAN,
];

/// Encapsulated transfer syntax ⇄ bulk-data media type (PS3.18 Table
/// 8.7.3-2/-3). The first row of each media type is its default syntax, used
/// when a part names the media type without a `transfer-syntax` parameter.
const TS_MEDIA_TYPES: &[(&str, &str)] = &[
    ("1.2.840.10008.1.2.4.70", "image/jpeg"),
    ("1.2.840.10008.1.2.4.50", "image/jpeg"),
    ("1.2.840.10008.1.2.4.51", "image/jpeg"),
    ("1.2.840.10008.1.2.4.57", "image/jpeg"),
    ("1.2.840.10008.1.2.5", "image/dicom-rle"),
    ("1.2.840.10008.1.2.4.80", "image/jls"),
    ("1.2.840.10008.1.2.4.81", "image/jls"),
    ("1.2.840.10008.1.2.4.90", "image/jp2"),
    ("1.2.840.10008.1.2.4.91", "image/jp2"),
    ("1.2.840.10008.1.2.4.92", "image/jpx"),
    ("1.2.840.10008.1.2.4.93", "image/jpx"),
    ("1.2.840.10008.1.2.4.201", "image/jphc"),
    ("1.2.840.10008.1.2.4.202", "image/jphc"),
    ("1.2.840.10008.1.2.4.203", "image/jphc"),
    ("1.2.840.10008.1.2.4.110", "image/jxl"),
    ("1.2.840.10008.1.2.4.111", "image/jxl"),
    ("1.2.840.10008.1.2.4.112", "image/jxl"),
    ("1.2.840.10008.1.2.4.100", "video/mpeg2"),
    ("1.2.840.10008.1.2.4.101", "video/mpeg2"),
    ("1.2.840.10008.1.2.4.102", "video/mp4"),
    ("1.2.840.10008.1.2.4.103", "video/mp4"),
    ("1.2.840.10008.1.2.4.104", "video/mp4"),
    ("1.2.840.10008.1.2.4.105", "video/mp4"),
    ("1.2.840.10008.1.2.4.106", "video/mp4"),
    ("1.2.840.10008.1.2.4.107", "video/H265"),
    ("1.2.840.10008.1.2.4.108", "video/H265"),
];

/// The bulk-data media type for an encapsulated transfer syntax.
pub(super) fn media_type_for_ts(ts: &str) -> Option<&'static str> {
    TS_MEDIA_TYPES
        .iter()
        .find(|(uid, _)| *uid == ts)
        .map(|(_, mt)| *mt)
}

/// The default transfer syntax for a bulk-data media type.
pub(super) fn default_ts_for_media_type(media_type: &str) -> Option<&'static str> {
    TS_MEDIA_TYPES
        .iter()
        .find(|(_, mt)| mt.eq_ignore_ascii_case(media_type))
        .map(|(uid, _)| *uid)
}

fn is_native_ts(ts: &str) -> bool {
    NATIVE_TRANSFER_SYNTAXES.contains(&ts)
}

// ---------------------------------------------------------------------------
// Element paths
// ---------------------------------------------------------------------------

/// Where an element sits: the chain of (sequence, item index) steps leading to
/// it, then its own tag. Nested bulk data — an Icon Image Sequence's pixel
/// data, say — is as addressable as top-level `7FE0,0010`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ElementPath {
    items: Vec<(Tag, u32)>,
    tag: Tag,
}

impl ElementPath {
    fn child(&self, item: u32, tag: Tag) -> Self {
        let mut items = self.items.clone();
        items.push((self.tag, item));
        Self { items, tag }
    }

    /// The tag of the top-level element this path lies under.
    pub fn top(&self) -> Tag {
        self.items.first().map_or(self.tag, |(t, _)| *t)
    }

    pub fn is_top_level(&self, tag: Tag) -> bool {
        self.items.is_empty() && self.tag == tag
    }

    fn selector(&self) -> AttributeSelector {
        let steps = self
            .items
            .iter()
            .map(|&(t, i)| AttributeSelectorStep::Nested { tag: t, item: i })
            .chain(std::iter::once(AttributeSelectorStep::Tag(self.tag)));
        AttributeSelector::new(steps).expect("a path always ends in a tag")
    }

    /// The element's JSON object inside a data set, if the path leads to one.
    fn json_mut<'a>(&self, dataset: &'a mut Value) -> Option<&'a mut Map<String, Value>> {
        let mut ds = dataset;
        for &(t, i) in &self.items {
            ds = ds
                .get_mut(tag_key(t))?
                .get_mut("Value")?
                .get_mut(i as usize)?;
        }
        ds.get_mut(tag_key(self.tag))?.as_object_mut()
    }
}

fn tag_key(Tag(g, e): Tag) -> String {
    format!("{g:04X}{e:04X}")
}

fn parse_tag_key(key: &str) -> Option<Tag> {
    if key.len() != 8 {
        return None;
    }
    let g = u16::from_str_radix(&key[..4], 16).ok()?;
    let e = u16::from_str_radix(&key[4..], 16).ok()?;
    Some(Tag(g, e))
}

// ---------------------------------------------------------------------------
// Retrieve: metadata → bulk references
// ---------------------------------------------------------------------------

/// One value the metadata names by `BulkDataURI` instead of carrying it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BulkRef {
    pub path: ElementPath,
    pub vr: VR,
    /// As the server wrote it: possibly relative to the metadata URL.
    pub uri: String,
}

impl BulkRef {
    /// Top-level Pixel Data: the one bulk value that may come back
    /// encapsulated and so decides the object's transfer syntax.
    pub fn is_pixel_data(&self) -> bool {
        self.path.is_top_level(TAG_PIXEL_DATA)
    }
}

/// A metadata data set made safe for `dicom-json`, with its bulk data
/// references taken out.
#[derive(Debug)]
pub(super) struct PreparedMetadata {
    /// Each bulk element is left as a bare `{"vr": …}` placeholder, filled in
    /// after deserialization.
    dataset: Value,
    pub bulk: Vec<BulkRef>,
    /// `InlineBinary` elements of a word-sized VR. `dicom-json` decodes every
    /// `InlineBinary` to bytes, which the Part-10 reader never does for `OW`/
    /// `OF`/…: code reading such an element as numbers would see one number
    /// per byte. They are re-typed after deserialization.
    retype: Vec<(ElementPath, VR)>,
}

/// Take a metadata data set apart: strip every `BulkDataURI` (recording where
/// it was) and smooth over what `dicom-json` rejects outright but servers do
/// send — a PN value without `Alphabetic`, `null` inside a numeric value, a
/// missing `vr`, fields it does not know. Missing or bad attributes degrade
/// with a log line, never fail the instance.
pub(super) fn prepare_metadata(mut dataset: Value) -> Result<PreparedMetadata, String> {
    if !dataset.is_object() {
        return Err("DICOM JSON metadata is not a data set object".to_owned());
    }
    let mut bulk = Vec::new();
    let mut retype = Vec::new();
    sanitize_dataset(&mut dataset, None, &mut bulk, &mut retype);
    Ok(PreparedMetadata {
        dataset,
        bulk,
        retype,
    })
}

fn sanitize_dataset(
    dataset: &mut Value,
    parent: Option<(&ElementPath, u32)>,
    bulk: &mut Vec<BulkRef>,
    retype: &mut Vec<(ElementPath, VR)>,
) {
    let Some(map) = dataset.as_object_mut() else {
        *dataset = Value::Object(Map::new());
        return;
    };
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        let Some(tag) = parse_tag_key(&key) else {
            warn!("DICOM JSON: dropping entry with malformed tag key {key:?}");
            map.remove(&key);
            continue;
        };
        // File meta belongs to the file, not the data set; ours is rebuilt.
        if parent.is_none() && tag.group() == 0x0002 {
            debug!("DICOM JSON: dropping file meta element {tag} from metadata");
            map.remove(&key);
            continue;
        }
        let path = match parent {
            Some((p, item)) => p.child(item, tag),
            None => ElementPath {
                items: Vec::new(),
                tag,
            },
        };
        let keep = match map.get_mut(&key).and_then(Value::as_object_mut) {
            Some(elem) => sanitize_element(elem, path, bulk, retype),
            None => {
                warn!("DICOM JSON: dropping {tag}: element is not an object");
                false
            }
        };
        if !keep {
            map.remove(&key);
        }
    }
}

/// Returns `false` when the element cannot be represented and is dropped.
fn sanitize_element(
    elem: &mut Map<String, Value>,
    path: ElementPath,
    bulk: &mut Vec<BulkRef>,
    retype: &mut Vec<(ElementPath, VR)>,
) -> bool {
    let tag = path.tag;
    elem.retain(|k, _| {
        let known = matches!(k.as_str(), "vr" | "Value" | "InlineBinary" | "BulkDataURI");
        if !known {
            debug!("DICOM JSON: ignoring field {k:?} of {tag}");
        }
        known
    });

    let vr = match elem.get("vr").and_then(Value::as_str) {
        Some(s) => s.parse::<VR>().unwrap_or(VR::UN),
        None => {
            let vr = StandardDataDictionary
                .by_tag(tag)
                .map_or(VR::UN, |e| e.vr.relaxed());
            debug!("DICOM JSON: {tag} has no vr, assuming {vr}");
            vr
        }
    };
    elem.insert("vr".to_owned(), Value::String(vr.to_string().to_owned()));

    if let Some(uri) = elem.remove("BulkDataURI") {
        elem.remove("Value");
        elem.remove("InlineBinary");
        match uri.as_str() {
            Some(uri) => bulk.push(BulkRef {
                path,
                vr,
                uri: uri.to_owned(),
            }),
            None => warn!("DICOM JSON: {tag} has a non-string BulkDataURI; left empty"),
        }
        return true;
    }

    if elem.contains_key("InlineBinary") {
        elem.remove("Value");
        if matches!(vr, VR::OW | VR::OF | VR::OD | VR::OL | VR::OV) {
            retype.push((path, vr));
        }
        return true;
    }

    let Some(values) = elem.get_mut("Value") else {
        return true;
    };
    let Some(items) = values.as_array_mut() else {
        warn!("DICOM JSON: {tag} Value is not an array; left empty");
        elem.remove("Value");
        return true;
    };
    match vr {
        VR::SQ => {
            for (i, item) in items.iter_mut().enumerate() {
                sanitize_dataset(item, Some((&path, i as u32)), bulk, retype);
            }
        }
        VR::PN => {
            for item in items.iter_mut() {
                match item {
                    Value::Object(o) => {
                        o.entry("Alphabetic")
                            .or_insert_with(|| Value::String(String::new()));
                        if o.get("Alphabetic").is_some_and(Value::is_null) {
                            o.insert("Alphabetic".to_owned(), Value::String(String::new()));
                        }
                    }
                    Value::String(s) => {
                        let mut o = Map::new();
                        o.insert("Alphabetic".to_owned(), Value::String(std::mem::take(s)));
                        *item = Value::Object(o);
                    }
                    _ => {
                        let mut o = Map::new();
                        o.insert("Alphabetic".to_owned(), Value::String(String::new()));
                        *item = Value::Object(o);
                    }
                }
            }
        }
        // Decimal/integer strings keep their multiplicity: an empty value is
        // representable.
        VR::DS | VR::IS => {
            for item in items.iter_mut().filter(|v| v.is_null()) {
                *item = Value::String(String::new());
            }
        }
        VR::UN => {
            warn!("DICOM JSON: dropping {tag}: a UN element cannot carry Value");
            return false;
        }
        VR::SS
        | VR::US
        | VR::SL
        | VR::UL
        | VR::SV
        | VR::UV
        | VR::FL
        | VR::FD
        | VR::OB
        | VR::OW
        | VR::OF
        | VR::OD
        | VR::OL
        | VR::OV
        | VR::AT
            if items.iter().any(Value::is_null) =>
        {
            warn!("DICOM JSON: {tag} ({vr}) has a null value; left empty");
            elem.remove("Value");
        }
        // Text VRs: `dicom-json` reads null as an empty string.
        _ => {}
    }
    true
}

// ---------------------------------------------------------------------------
// Retrieve: bulk responses
// ---------------------------------------------------------------------------

/// One part of a bulk-data response (or the whole of a non-multipart one).
#[derive(Debug, Clone)]
pub(super) struct BulkPart {
    pub content_type: Option<String>,
    pub body: Bytes,
}

/// A fetched bulk value.
#[derive(Debug, Clone)]
pub(super) enum BulkValue {
    /// The value's bytes; native pixel data is little endian (PS3.18 §8.7.3).
    Native(Bytes),
    /// Encapsulated pixel data, one fragment per frame.
    Frames {
        transfer_syntax: String,
        frames: Vec<Bytes>,
    },
}

/// Interpret the parts of a bulk-data response.
///
/// Parts of `application/octet-stream` without an encapsulated
/// `transfer-syntax` are native bytes and are concatenated (a server may split
/// native pixel data per frame). A compressed media type, or an octet stream
/// labelled with an encapsulated syntax, is one frame per part. Only `pixel`
/// data may come back encapsulated.
pub(super) fn bulk_value_from_parts(
    parts: Vec<BulkPart>,
    pixel: bool,
) -> Result<BulkValue, String> {
    if parts.is_empty() {
        return Err("bulk data response has no parts".to_owned());
    }
    let mut encapsulated_ts: Option<String> = None;
    let mut native = 0usize;
    for part in &parts {
        let ct = part.content_type.as_deref().unwrap_or(OCTET_STREAM);
        let bare = bare_media_type(ct);
        let ts = media_type_param(ct, "transfer-syntax").filter(|ts| *ts != "*");
        let part_ts = if bare == OCTET_STREAM {
            ts.filter(|ts| !is_native_ts(ts)).map(str::to_owned)
        } else {
            Some(
                ts.or_else(|| default_ts_for_media_type(&bare))
                    .ok_or_else(|| format!("bulk data part has unknown media type {ct}"))?
                    .to_owned(),
            )
        };
        match part_ts {
            None => native += 1,
            Some(ts) => match &encapsulated_ts {
                Some(prev) if *prev != ts => {
                    return Err(format!(
                        "bulk data parts disagree on transfer syntax ({prev} vs {ts})"
                    ));
                }
                _ => encapsulated_ts = Some(ts),
            },
        }
    }

    match encapsulated_ts {
        Some(ts) if pixel && native == 0 => Ok(BulkValue::Frames {
            transfer_syntax: ts,
            frames: parts.into_iter().map(|p| p.body).collect(),
        }),
        Some(ts) if pixel => Err(format!(
            "pixel data response mixes native and encapsulated ({ts}) parts"
        )),
        Some(ts) => Err(format!(
            "a non-pixel bulk value came back encapsulated ({ts})"
        )),
        None if parts.len() == 1 => Ok(BulkValue::Native(
            parts.into_iter().next().expect("one part").body,
        )),
        None => {
            let mut all = Vec::with_capacity(parts.iter().map(|p| p.body.len()).sum());
            for p in &parts {
                all.extend_from_slice(&p.body);
            }
            Ok(BulkValue::Native(Bytes::from(all)))
        }
    }
}

/// A primitive of the type the Part-10 reader would have produced for `vr`,
/// from little-endian bytes.
fn typed_primitive(vr: VR, bytes: &[u8]) -> PrimitiveValue {
    fn chunks<const N: usize, T>(bytes: &[u8], f: fn([u8; N]) -> T) -> Option<Vec<T>> {
        bytes.len().is_multiple_of(N).then(|| {
            bytes
                .chunks_exact(N)
                .map(|c| f(c.try_into().expect("exact chunk")))
                .collect()
        })
    }
    let typed = match vr {
        VR::OW => chunks(bytes, u16::from_le_bytes).map(|v| PrimitiveValue::U16(v.into())),
        VR::OF => chunks(bytes, f32::from_le_bytes).map(|v| PrimitiveValue::F32(v.into())),
        VR::OD => chunks(bytes, f64::from_le_bytes).map(|v| PrimitiveValue::F64(v.into())),
        VR::OL => chunks(bytes, u32::from_le_bytes).map(|v| PrimitiveValue::U32(v.into())),
        VR::OV => chunks(bytes, u64::from_le_bytes).map(|v| PrimitiveValue::U64(v.into())),
        _ => None,
    };
    typed.unwrap_or_else(|| {
        if !matches!(vr, VR::OB | VR::UN) {
            warn!(
                "DICOM JSON: {} bytes do not fit VR {vr}; kept as bytes",
                bytes.len()
            );
        }
        PrimitiveValue::from(bytes.to_vec())
    })
}

/// Build the retrieved instance.
///
/// Top-level elements at or past `stop_tag` are left out, as the bounded
/// Part-10 parse leaves them out — and their bulk data is never requested,
/// which is the real gain: an RT Dose header costs one metadata request and
/// no pixel transfer. `fetch` is called once per remaining bulk reference, in
/// order.
pub(super) fn assemble(
    prepared: PreparedMetadata,
    stop_tag: Option<Tag>,
    mut fetch: impl FnMut(&BulkRef) -> Result<BulkValue, String>,
) -> Result<DefaultDicomObject, String> {
    let PreparedMetadata {
        mut dataset,
        bulk,
        retype,
    } = prepared;
    let wanted = |path: &ElementPath| stop_tag.is_none_or(|stop| path.top() < stop);
    if let (Some(stop), Some(map)) = (stop_tag, dataset.as_object_mut()) {
        map.retain(|k, _| parse_tag_key(k).is_some_and(|t| t < stop));
    }

    let mut obj: InMemDicomObject = dicom_json::from_value(dataset)
        .map_err(|e| format!("DICOM JSON metadata does not parse: {e}"))?;

    for (path, vr) in retype.iter().filter(|(p, _)| wanted(p)) {
        let _ = obj.update_value_at(path.selector(), |v| {
            if let DicomValue::Primitive(p @ PrimitiveValue::U8(_)) = v {
                *p = typed_primitive(*vr, &p.to_bytes());
            }
        });
    }

    let mut transfer_syntax = uids::EXPLICIT_VR_LITTLE_ENDIAN.to_owned();
    for bref in bulk.iter().filter(|b| wanted(&b.path)) {
        let value = fetch(bref)
            .map_err(|e| format!("bulk data {} for {}: {e}", bref.uri, bref.path.tag))?;
        let new_value: DicomValue<InMemDicomObject, Vec<u8>> = match value {
            BulkValue::Native(bytes) => DicomValue::Primitive(typed_primitive(bref.vr, &bytes)),
            BulkValue::Frames {
                transfer_syntax: ts,
                frames,
            } => {
                if !bref.is_pixel_data() {
                    return Err(format!(
                        "{} came back encapsulated; only top-level pixel data may be",
                        bref.path.tag
                    ));
                }
                transfer_syntax = ts;
                DicomValue::PixelSequence(PixelFragmentSequence::new(
                    Vec::<u32>::new(),
                    frames.into_iter().map(|f| f.to_vec()).collect::<Vec<_>>(),
                ))
            }
        };
        if bref.path.items.is_empty() {
            let vr = if matches!(new_value, DicomValue::PixelSequence(_)) {
                VR::OB
            } else {
                bref.vr
            };
            obj.put(DataElement::new(bref.path.tag, vr, new_value));
        } else {
            let mut slot = Some(new_value);
            obj.update_value_at(bref.path.selector(), |v| {
                if let Some(nv) = slot.take() {
                    *v = nv;
                }
            })
            .map_err(|e| format!("cannot place bulk data at {}: {e}", bref.path.tag))?;
        }
    }

    obj.with_meta(FileMetaTableBuilder::new().transfer_syntax(transfer_syntax))
        .map_err(|e| format!("cannot build file meta: {e}"))
}

// ---------------------------------------------------------------------------
// Store: object → STOW-RS JSON body
// ---------------------------------------------------------------------------

/// A value taken out of the data set to travel as bulk data.
enum StowBulk<'a> {
    /// Little-endian bytes, one `application/octet-stream` part.
    Native(Cow<'a, [u8]>),
    /// Encapsulated pixel data, one part per frame.
    Frames {
        media_type: &'static str,
        frames: Vec<Cow<'a, [u8]>>,
    },
}

/// A ready STOW-RS JSON request body.
pub(super) struct StowJsonBody {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Encode an instance as a STOW-RS `multipart/related;
/// type="application/dicom+json"` body: the data set as JSON first, then one
/// part per bulk value with `Content-Location` equal to its `BulkDataURI`
/// (`bulk/<n>`, or `bulk/<n>/frames/<k>` for the frames of multi-frame
/// encapsulated pixel data).
pub(super) fn encode_stow_json(obj: &DefaultDicomObject) -> Result<StowJsonBody, String> {
    let ts = obj
        .meta()
        .transfer_syntax()
        .trim_end_matches(['\0', ' '])
        .to_owned();
    if ts == EXPLICIT_VR_BIG_ENDIAN {
        return Err(
            "instance is Explicit VR Big Endian, which DICOM JSON bulk data cannot carry \
             (it is little endian); store it with the binary instance encoding"
                .to_owned(),
        );
    }

    let mut bulk: Vec<(ElementPath, StowBulk<'_>)> = Vec::new();
    let nframes = obj
        .get(TAG_NUMBER_OF_FRAMES)
        .and_then(|e| e.to_int::<u32>().ok())
        .unwrap_or(1)
        .max(1);
    let dataset = strip_bulk(obj, None, &ts, nframes, &mut bulk)?;

    let mut json = dicom_json::to_value(&dataset).map_err(|e| format!("DICOM JSON: {e}"))?;
    for (i, (path, _)) in bulk.iter().enumerate() {
        let elem = path
            .json_mut(&mut json)
            .ok_or_else(|| format!("bulk element {} missing from JSON", path.tag))?;
        elem.remove("Value");
        elem.remove("InlineBinary");
        elem.insert("BulkDataURI".to_owned(), Value::String(format!("bulk/{i}")));
    }

    let boundary = format!("dicom_{}", uuid::Uuid::new_v4().simple());
    let metadata =
        serde_json::to_vec(&Value::Array(vec![json])).map_err(|e| format!("DICOM JSON: {e}"))?;
    let bulk_len: usize = bulk
        .iter()
        .map(|(_, b)| match b {
            StowBulk::Native(bytes) => bytes.len() + 128,
            StowBulk::Frames { frames, .. } => frames.iter().map(|f| f.len() + 160).sum(),
        })
        .sum();
    let mut body = Vec::with_capacity(metadata.len() + bulk_len + 256);
    let mut part = |headers: &str, content: &[u8]| {
        body.extend_from_slice(format!("--{boundary}\r\n{headers}\r\n").as_bytes());
        body.extend_from_slice(content);
        body.extend_from_slice(b"\r\n");
    };
    part("Content-Type: application/dicom+json\r\n", &metadata);
    for (i, (_, value)) in bulk.iter().enumerate() {
        match value {
            StowBulk::Native(bytes) => part(
                &format!("Content-Type: {OCTET_STREAM}\r\nContent-Location: bulk/{i}\r\n"),
                bytes,
            ),
            StowBulk::Frames { media_type, frames } => {
                for (k, frame) in frames.iter().enumerate() {
                    let location = if frames.len() == 1 {
                        format!("bulk/{i}")
                    } else {
                        format!("bulk/{i}/frames/{}", k + 1)
                    };
                    part(
                        &format!(
                            "Content-Type: {media_type}; transfer-syntax={ts}\r\n\
                             Content-Location: {location}\r\n"
                        ),
                        frame,
                    );
                }
            }
        }
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

    Ok(StowJsonBody {
        content_type: format!(
            "multipart/related; type=\"application/dicom+json\"; boundary=\"{boundary}\""
        ),
        body,
    })
}

/// Copy `obj` with every bulk candidate replaced by an empty placeholder of
/// the same VR, collecting the taken-out values into `bulk`.
fn strip_bulk<'a>(
    obj: &'a InMemDicomObject,
    parent: Option<(&ElementPath, u32)>,
    ts: &str,
    nframes: u32,
    bulk: &mut Vec<(ElementPath, StowBulk<'a>)>,
) -> Result<InMemDicomObject, String> {
    let mut out = InMemDicomObject::new_empty();
    for e in obj.iter() {
        let tag = e.header().tag;
        let vr = e.header().vr;
        let path = match parent {
            Some((p, item)) => p.child(item, tag),
            None => ElementPath {
                items: Vec::new(),
                tag,
            },
        };
        match e.value() {
            DicomValue::PixelSequence(seq) => {
                if parent.is_some() {
                    return Err(format!(
                        "nested encapsulated pixel data at {tag} cannot be sent as DICOM JSON; \
                         use the binary instance encoding"
                    ));
                }
                let media_type = media_type_for_ts(ts).ok_or_else(|| {
                    format!(
                        "transfer syntax {ts} has no DICOM JSON bulk-data media type; \
                         use the binary instance encoding"
                    )
                })?;
                let fragments = seq.fragments();
                let frames: Vec<Cow<'a, [u8]>> = if fragments.len() == nframes as usize {
                    fragments
                        .iter()
                        .map(|f| Cow::Borrowed(f.as_slice()))
                        .collect()
                } else if nframes == 1 {
                    vec![Cow::Owned(fragments.concat())]
                } else {
                    return Err(format!(
                        "pixel data has {} fragments for {nframes} frames; frames split \
                         across fragments are not supported with DICOM JSON yet — use the \
                         binary instance encoding",
                        fragments.len()
                    ));
                };
                out.put(DataElement::new(tag, vr, PrimitiveValue::Empty));
                bulk.push((path, StowBulk::Frames { media_type, frames }));
            }
            DicomValue::Sequence(seq) => {
                let items = seq
                    .items()
                    .iter()
                    .enumerate()
                    .map(|(i, item)| strip_bulk(item, Some((&path, i as u32)), ts, nframes, bulk))
                    .collect::<Result<Vec<_>, _>>()?;
                out.put(DataElement::new(tag, VR::SQ, DataSetSequence::from(items)));
            }
            DicomValue::Primitive(p) => {
                let binary = matches!(
                    vr,
                    VR::OB | VR::OW | VR::OF | VR::OD | VR::OL | VR::OV | VR::UN
                );
                let pixel = parent.is_none()
                    && matches!(
                        tag,
                        TAG_PIXEL_DATA | TAG_FLOAT_PIXEL_DATA | TAG_DOUBLE_FLOAT_PIXEL_DATA
                    );
                // `to_bytes` is the in-memory (native) byte order; every
                // platform this builds for is little endian, as DICOM JSON
                // bulk data is.
                let bytes = binary.then(|| p.to_bytes());
                match bytes {
                    Some(bytes) if pixel || bytes.len() > STOW_INLINE_LIMIT => {
                        out.put(DataElement::new(tag, vr, PrimitiveValue::Empty));
                        bulk.push((path, StowBulk::Native(bytes)));
                    }
                    _ => {
                        out.put(e.clone());
                    }
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::json::multipart_parts;
    use super::*;
    use dicom_core::dicom_value;
    use serde_json::json;

    // ── Bulk reference walk ───────────────────────────────────────────────

    #[test]
    fn bulk_references_are_found_top_level_and_nested() {
        let ds = json!({
            "00080018": {"vr": "UI", "Value": ["1.2.3"]},
            "00880200": {"vr": "SQ", "Value": [
                {"00280010": {"vr": "US", "Value": [64]}},
                {"7FE00010": {"vr": "OB", "BulkDataURI": "bulk/icon"}}
            ]},
            "7FE00010": {"vr": "OW", "BulkDataURI": "https://pacs/x/bulk/7fe00010"}
        });
        let prepared = prepare_metadata(ds).unwrap();
        assert_eq!(prepared.bulk.len(), 2);

        let icon = &prepared.bulk[0];
        assert_eq!(icon.uri, "bulk/icon");
        assert_eq!(icon.vr, VR::OB);
        assert_eq!(icon.path.top(), Tag(0x0088, 0x0200));
        assert_eq!(icon.path.items, vec![(Tag(0x0088, 0x0200), 1)]);
        assert!(
            !icon.is_pixel_data(),
            "nested pixel data is not the object's"
        );

        let px = &prepared.bulk[1];
        assert!(px.is_pixel_data());
        assert_eq!(px.vr, VR::OW);

        // Stripped JSON deserializes cleanly and the nested value lands in
        // its item; the pixel data past the stop tag is never asked for.
        let mut asked = Vec::new();
        let obj = assemble(prepared, Some(TAG_PIXEL_DATA), |b| {
            asked.push(b.uri.clone());
            Ok(BulkValue::Native(Bytes::from_static(&[9, 9])))
        })
        .unwrap();
        assert_eq!(asked, vec!["bulk/icon"]);
        assert_eq!(
            obj.meta()
                .media_storage_sop_instance_uid()
                .trim_end_matches('\0'),
            "1.2.3"
        );
        let icon = obj
            .value_at((Tag(0x0088, 0x0200), 1, TAG_PIXEL_DATA))
            .unwrap();
        assert_eq!(&icon.to_bytes().unwrap()[..], &[9, 9]);
    }

    #[test]
    fn relative_bulk_uris_resolve_against_the_metadata_url() {
        let base = reqwest::Url::parse(
            "https://pacs.example.org/dicom-web/studies/1/series/2/instances/3/metadata",
        )
        .unwrap();
        assert_eq!(
            base.join("bulk/7fe00010").unwrap().as_str(),
            "https://pacs.example.org/dicom-web/studies/1/series/2/instances/3/bulk/7fe00010"
        );
        assert_eq!(
            base.join("https://other.example.org/b").unwrap().as_str(),
            "https://other.example.org/b"
        );
    }

    #[test]
    fn stop_tag_skips_bulk_fetches_past_it() {
        let ds = json!({
            "00080018": {"vr": "UI", "Value": ["1.2.3"]},
            "30040002": {"vr": "CS", "Value": ["GY"]},
            "7FE00010": {"vr": "OW", "BulkDataURI": "bulk/px"}
        });
        let prepared = prepare_metadata(ds).unwrap();
        let mut fetched = 0;
        let obj = assemble(prepared, Some(Tag(0x7FE0, 0x0010)), |_| {
            fetched += 1;
            Err("must not fetch".into())
        })
        .unwrap();
        assert_eq!(fetched, 0);
        assert!(obj.get(TAG_PIXEL_DATA).is_none());
        assert!(obj.get(Tag(0x3004, 0x0002)).is_some());
    }

    #[test]
    fn what_dicom_json_rejects_is_smoothed_over() {
        let ds = json!({
            "00100010": {"vr": "PN", "Value": [{"Ideographic": "x"}, null, "Doe^Jane"]},
            "00280010": {"vr": "US", "Value": [null]},
            "00200013": {"Value": [5]},
            "00201041": {"vr": "DS", "Value": [1.5, null]},
            "00091001": {"vr": "UN", "Value": ["?"]},
            "00081030": {"vr": "LO", "Value": ["study"], "Private": true},
            "00020010": {"vr": "UI", "Value": ["1.2.840.10008.1.2.1"]},
            "nonsense": {}
        });
        let obj = assemble(prepare_metadata(ds).unwrap(), None, |_| unreachable!()).unwrap();
        assert_eq!(
            obj.get(Tag(0x0010, 0x0010)).unwrap().value().multiplicity(),
            3
        );
        assert!(
            obj.get(Tag(0x0028, 0x0010))
                .unwrap()
                .value()
                .primitive()
                .unwrap()
                .multiplicity()
                == 0
        );
        let inum = obj.get(Tag(0x0020, 0x0013)).unwrap();
        assert_eq!(inum.header().vr, VR::IS, "vr taken from the dictionary");
        assert_eq!(inum.to_int::<i32>().unwrap(), 5);
        assert!(obj.get(Tag(0x0009, 0x1001)).is_none());
        assert!(obj.get(Tag(0x0008, 0x1030)).is_some());
    }

    #[test]
    fn inline_binary_of_word_vrs_is_retyped() {
        // [1, 2] as little-endian u16.
        let ds = json!({"00283006": {"vr": "OW", "InlineBinary": "AQACAA=="}});
        let obj = assemble(prepare_metadata(ds).unwrap(), None, |_| unreachable!()).unwrap();
        let v = obj
            .get(Tag(0x0028, 0x3006))
            .unwrap()
            .value()
            .primitive()
            .unwrap();
        assert_eq!(v, &dicom_value!(U16, [1, 2]));
    }

    // ── Bulk responses ────────────────────────────────────────────────────

    fn part(ct: &str, body: &[u8]) -> BulkPart {
        BulkPart {
            content_type: Some(ct.to_owned()),
            body: Bytes::copy_from_slice(body),
        }
    }

    #[test]
    fn native_parts_concatenate_and_compressed_parts_become_frames() {
        let v = bulk_value_from_parts(
            vec![part(OCTET_STREAM, b"ab"), part(OCTET_STREAM, b"cd")],
            true,
        )
        .unwrap();
        assert!(matches!(v, BulkValue::Native(b) if &b[..] == b"abcd"));

        let v = bulk_value_from_parts(
            vec![
                part("image/jls; transfer-syntax=1.2.840.10008.1.2.4.81", b"f1"),
                part("image/jls; transfer-syntax=1.2.840.10008.1.2.4.81", b"f2"),
            ],
            true,
        )
        .unwrap();
        let BulkValue::Frames {
            transfer_syntax,
            frames,
        } = v
        else {
            panic!("expected frames")
        };
        assert_eq!(transfer_syntax, "1.2.840.10008.1.2.4.81");
        assert_eq!(frames.len(), 2);

        // Media type alone → its default syntax.
        let v = bulk_value_from_parts(vec![part("image/jp2", b"f")], true).unwrap();
        assert!(
            matches!(v, BulkValue::Frames { transfer_syntax, .. } if transfer_syntax == "1.2.840.10008.1.2.4.90")
        );
        // A native syntax on an octet stream is still native.
        let v = bulk_value_from_parts(
            vec![part(
                "application/octet-stream; transfer-syntax=1.2.840.10008.1.2.1",
                b"x",
            )],
            true,
        )
        .unwrap();
        assert!(matches!(v, BulkValue::Native(_)));
        // Only pixel data may be encapsulated.
        assert!(bulk_value_from_parts(vec![part("image/jls", b"f")], false).is_err());
        assert!(bulk_value_from_parts(vec![part("image/unknown", b"f")], true).is_err());
    }

    #[test]
    fn transfer_syntax_media_type_table() {
        assert_eq!(
            media_type_for_ts("1.2.840.10008.1.2.4.80"),
            Some("image/jls")
        );
        assert_eq!(
            media_type_for_ts("1.2.840.10008.1.2.4.50"),
            Some("image/jpeg")
        );
        assert_eq!(
            default_ts_for_media_type("image/jpeg"),
            Some("1.2.840.10008.1.2.4.70")
        );
        assert_eq!(
            default_ts_for_media_type("image/jphc"),
            Some("1.2.840.10008.1.2.4.201")
        );
        assert_eq!(media_type_for_ts("1.2.3.4.5"), None);
        // Every media type round-trips to a syntax that maps back to it.
        for (ts, mt) in TS_MEDIA_TYPES {
            assert_eq!(media_type_for_ts(ts), Some(*mt));
            assert_eq!(
                media_type_for_ts(default_ts_for_media_type(mt).unwrap()),
                Some(*mt)
            );
        }
    }

    // ── STOW body ⇄ retrieve assembler round trip ─────────────────────────

    fn base_elements(frames: u32) -> Vec<DataElement<InMemDicomObject>> {
        vec![
            DataElement::new(Tag(0x0008, 0x0016), VR::UI, "1.2.840.10008.5.1.4.1.1.481.2"),
            DataElement::new(Tag(0x0008, 0x0018), VR::UI, "2.25.42"),
            DataElement::new(Tag(0x0010, 0x0010), VR::PN, "Doe^John"),
            DataElement::new(Tag(0x0028, 0x0008), VR::IS, frames.to_string()),
            DataElement::new(Tag(0x0028, 0x0010), VR::US, dicom_value!(U16, [2])),
            DataElement::new(Tag(0x0028, 0x0011), VR::US, dicom_value!(U16, [2])),
            DataElement::new(
                Tag(0x3004, 0x000C),
                VR::DS,
                dicom_value!(Strs, ["0".to_owned(), "2.5".to_owned()]),
            ),
            // A small binary value stays inline, a large one goes out as bulk.
            DataElement::new(Tag(0x0009, 0x0010), VR::LO, "PRIV"),
            DataElement::new(
                Tag(0x0009, 0x1001),
                VR::OB,
                PrimitiveValue::from(vec![7u8; 10]),
            ),
            DataElement::new(
                Tag(0x0009, 0x1002),
                VR::OW,
                PrimitiveValue::U16((0..5000u16).collect()),
            ),
            DataElement::new(
                Tag(0x0088, 0x0200),
                VR::SQ,
                DataSetSequence::from(vec![InMemDicomObject::from_element_iter([
                    DataElement::new(Tag(0x0028, 0x0010), VR::US, dicom_value!(U16, [64])),
                    DataElement::new(
                        TAG_PIXEL_DATA,
                        VR::OB,
                        PrimitiveValue::from(vec![3u8; 64 * 64]),
                    ),
                ])]),
            ),
        ]
    }

    /// Feed a STOW body's parts back as the bulk source of the retrieve
    /// assembler, as a server echoing its own `Content-Location`s would.
    fn round_trip(obj: &DefaultDicomObject) -> DefaultDicomObject {
        let stow = encode_stow_json(obj).unwrap();
        let parts = multipart_parts(&stow.body, Some(&stow.content_type)).unwrap();
        let body = Bytes::from(stow.body.clone());
        let header =
            |p: &super::super::json::PartRange, n: &str| p.header(&body, n).map(str::to_owned);
        assert_eq!(
            header(&parts[0], "content-type").as_deref(),
            Some("application/dicom+json")
        );
        let metadata: Vec<Value> = serde_json::from_slice(&body[parts[0].body.clone()]).unwrap();
        let prepared = prepare_metadata(metadata.into_iter().next().unwrap()).unwrap();
        assemble(prepared, None, |bref| {
            let frames_prefix = format!("{}/frames/", bref.uri);
            let found: Vec<BulkPart> = parts[1..]
                .iter()
                .filter(|p| {
                    header(p, "content-location")
                        .is_some_and(|l| l == bref.uri || l.starts_with(&frames_prefix))
                })
                .map(|p| BulkPart {
                    content_type: header(p, "content-type"),
                    body: body.slice(p.body.clone()),
                })
                .collect();
            bulk_value_from_parts(found, bref.is_pixel_data())
        })
        .unwrap()
    }

    fn assert_same_dataset(a: &InMemDicomObject, b: &InMemDicomObject) {
        let tags_a: Vec<Tag> = a.iter().map(|e| e.header().tag).collect();
        let tags_b: Vec<Tag> = b.iter().map(|e| e.header().tag).collect();
        assert_eq!(tags_a, tags_b);
        for (ea, eb) in a.iter().zip(b.iter()) {
            let tag = ea.header().tag;
            match (ea.value(), eb.value()) {
                (DicomValue::Sequence(sa), DicomValue::Sequence(sb)) => {
                    assert_eq!(sa.items().len(), sb.items().len(), "{tag}");
                    for (ia, ib) in sa.items().iter().zip(sb.items()) {
                        assert_same_dataset(ia, ib);
                    }
                }
                (DicomValue::PixelSequence(pa), DicomValue::PixelSequence(pb)) => {
                    assert_eq!(pa.fragments(), pb.fragments(), "{tag}");
                }
                (DicomValue::Primitive(pa), DicomValue::Primitive(pb)) => {
                    assert_eq!(ea.header().vr, eb.header().vr, "{tag}");
                    assert_eq!(pa.to_bytes(), pb.to_bytes(), "{tag}");
                }
                _ => panic!("{tag}: value kinds differ"),
            }
        }
    }

    #[test]
    fn a_native_multi_frame_object_round_trips() {
        let mut elements = base_elements(3);
        elements.push(DataElement::new(
            TAG_PIXEL_DATA,
            VR::OW,
            PrimitiveValue::U16((0..12u16).collect()),
        ));
        let obj = InMemDicomObject::from_element_iter(elements)
            .with_meta(FileMetaTableBuilder::new().transfer_syntax(uids::EXPLICIT_VR_LITTLE_ENDIAN))
            .unwrap();

        let back = round_trip(&obj);
        assert_eq!(
            back.meta().transfer_syntax().trim_end_matches('\0'),
            uids::EXPLICIT_VR_LITTLE_ENDIAN
        );
        assert_same_dataset(&obj, &back);
        // Word-sized bulk comes back as words, as the Part-10 reader gives it.
        assert!(matches!(
            back.get(TAG_PIXEL_DATA).unwrap().value().primitive(),
            Some(PrimitiveValue::U16(_))
        ));
    }

    #[test]
    fn an_encapsulated_multi_frame_object_round_trips() {
        let mut elements = base_elements(2);
        elements.push(DataElement::new(
            TAG_PIXEL_DATA,
            VR::OB,
            PixelFragmentSequence::new(Vec::<u32>::new(), vec![vec![1u8, 2, 3, 4], vec![5u8, 6]]),
        ));
        let obj = InMemDicomObject::from_element_iter(elements)
            .with_meta(FileMetaTableBuilder::new().transfer_syntax("1.2.840.10008.1.2.4.80"))
            .unwrap();

        let back = round_trip(&obj);
        assert_eq!(
            back.meta().transfer_syntax().trim_end_matches('\0'),
            "1.2.840.10008.1.2.4.80"
        );
        assert_same_dataset(&obj, &back);
    }

    #[test]
    fn unsupported_sources_fail_with_a_hint_at_the_binary_encoding() {
        let mut elements = base_elements(1);
        elements.push(DataElement::new(
            TAG_PIXEL_DATA,
            VR::OB,
            PixelFragmentSequence::new(Vec::<u32>::new(), vec![vec![1u8, 2]]),
        ));
        let unmapped = InMemDicomObject::from_element_iter(elements)
            .with_meta(FileMetaTableBuilder::new().transfer_syntax("1.2.3.4.5.6"))
            .unwrap();
        let err = encode_stow_json(&unmapped).err().unwrap();
        assert!(
            err.contains("1.2.3.4.5.6") && err.contains("binary"),
            "{err}"
        );

        let big_endian = InMemDicomObject::from_element_iter(base_elements(1))
            .with_meta(FileMetaTableBuilder::new().transfer_syntax(EXPLICIT_VR_BIG_ENDIAN))
            .unwrap();
        let err = encode_stow_json(&big_endian).err().unwrap();
        assert!(err.contains("Big Endian"), "{err}");
    }
}
