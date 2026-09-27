//! Store: a DICOM object → a STOW-RS DICOM JSON request body.

use std::borrow::Cow;

use dicom_core::value::{DataSetSequence, Value as DicomValue};
use dicom_core::{DataElement, PrimitiveValue, VR};
use dicom_object::{DefaultDicomObject, InMemDicomObject};
use serde_json::Value;

use super::{
    EXPLICIT_VR_BIG_ENDIAN, ElementPath, OCTET_STREAM, STOW_INLINE_LIMIT,
    TAG_DOUBLE_FLOAT_PIXEL_DATA, TAG_FLOAT_PIXEL_DATA, TAG_NUMBER_OF_FRAMES, TAG_PIXEL_DATA,
    media_type_for_ts,
};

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
pub(in super::super) struct StowJsonBody {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Encode an instance as a STOW-RS `multipart/related;
/// type="application/dicom+json"` body: the data set as JSON first, then one
/// part per bulk value with `Content-Location` equal to its `BulkDataURI`
/// (`bulk/<n>`, or `bulk/<n>/frames/<k>` for the frames of multi-frame
/// encapsulated pixel data).
pub(in super::super) fn encode_stow_json(obj: &DefaultDicomObject) -> Result<StowJsonBody, String> {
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
