//! Retrieve: DICOM JSON metadata plus fetched bulk data → a DICOM object.

use bytes::Bytes;
use dicom_core::value::{PixelFragmentSequence, Value as DicomValue};
use dicom_core::{DataDictionary, DataElement, PrimitiveValue, Tag, VR};
use dicom_dictionary_std::{StandardDataDictionary, uids};
use dicom_object::meta::FileMetaTableBuilder;
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use log::{debug, warn};
use serde_json::{Map, Value};

use super::super::json::{bare_media_type, media_type_param};
use super::{ElementPath, OCTET_STREAM, default_ts_for_media_type, is_native_ts, parse_tag_key};
use dicom_dictionary_std::tags;

// ---------------------------------------------------------------------------
// Retrieve: metadata → bulk references
// ---------------------------------------------------------------------------

/// One value the metadata names by `BulkDataURI` instead of carrying it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct BulkRef {
    pub path: ElementPath,
    pub vr: VR,
    /// As the server wrote it: possibly relative to the metadata URL.
    pub uri: String,
}

impl BulkRef {
    /// Top-level Pixel Data: the one bulk value that may come back
    /// encapsulated and so decides the object's transfer syntax.
    pub fn is_pixel_data(&self) -> bool {
        self.path.is_top_level(tags::PIXEL_DATA)
    }
}

/// A metadata data set made safe for `dicom-json`, with its bulk data
/// references taken out.
#[derive(Debug)]
pub(in super::super) struct PreparedMetadata {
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
pub(in super::super) fn prepare_metadata(mut dataset: Value) -> Result<PreparedMetadata, String> {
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

/// A QIDO-RS answer data set as an object, smoothed exactly as a retrieved
/// one's metadata is. A query answer is never completed by fetching bulk
/// data: any value it names by `BulkDataURI` stays empty.
///
/// An element sent bare (`{"vr":"SQ"}`) or with an empty `Value` is kept, as
/// an empty element: to a caller asking what the archive answered, "present
/// and empty" differs from "left out" (plan-57).
pub(in super::super) fn query_answer_object(dataset: Value) -> Result<InMemDicomObject, String> {
    let PreparedMetadata {
        dataset,
        bulk: _,
        retype,
    } = prepare_metadata(dataset)?;
    let mut obj: InMemDicomObject = dicom_json::from_value(dataset)
        .map_err(|e| format!("DICOM JSON query answer does not parse: {e}"))?;
    for (path, vr) in &retype {
        let _ = obj.update_value_at(path.selector(), |v| {
            if let DicomValue::Primitive(p @ PrimitiveValue::U8(_)) = v {
                *p = typed_primitive(*vr, &p.to_bytes());
            }
        });
    }
    Ok(obj)
}

// ---------------------------------------------------------------------------
// Retrieve: bulk responses
// ---------------------------------------------------------------------------

/// One part of a bulk-data response (or the whole of a non-multipart one).
#[derive(Debug, Clone)]
pub(in super::super) struct BulkPart {
    pub content_type: Option<String>,
    pub body: Bytes,
}

/// A fetched bulk value.
#[derive(Debug, Clone)]
pub(in super::super) enum BulkValue {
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
pub(in super::super) fn bulk_value_from_parts(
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
pub(in super::super) fn assemble(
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
