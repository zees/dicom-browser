//! HTTP bodies: content coding, `multipart/related` (split while it
//! streams, so only one part is held at a time), and the DICOMweb payloads —
//! Part-10 instances, DICOM JSON, STOW-RS responses.

use std::io::Read;
use std::sync::Arc;

use dicom_core::Tag;
use dicom_encoding::TransferSyntaxIndex as _;
use dicom_object::InMemDicomObject;
use dicom_object::meta::FileMetaTable;
use dicom_transfer_syntax_registry::TransferSyntaxRegistry;
use flate2::read::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};

use crate::dimse::{SUMMARY_TAGS, obj_str};
use crate::model::{
    BodyContent, BodyPart, DatasetRef, DatasetStorage, HttpBody, StowInstance, StowOutcome,
    StudySeen, header,
};
use crate::spill::Spill;

/// Largest body (or multipart part) held for decoding; larger ones are only
/// counted.
pub(crate) const BODY_KEEP_MAX: usize = 256 << 20;
/// Text bodies are kept up to this size.
const TEXT_KEEP_MAX: usize = 4 << 20;
/// A part's headers must fit in this.
const PART_HEAD_MAX: usize = 16 << 10;

const TAG_SOP_CLASS: Tag = Tag(0x0008, 0x0016);
const TAG_SOP_INSTANCE: Tag = Tag(0x0008, 0x0018);
const TAG_REFERENCED_SOP_CLASS: Tag = Tag(0x0008, 0x1150);
const TAG_REFERENCED_SOP_INSTANCE: Tag = Tag(0x0008, 0x1155);
const TAG_WARNING_REASON: Tag = Tag(0x0008, 0x1196);
const TAG_FAILURE_REASON: Tag = Tag(0x0008, 0x1197);
const TAG_FAILED_SOP_SEQUENCE: Tag = Tag(0x0008, 0x1198);
const TAG_REFERENCED_SOP_SEQUENCE: Tag = Tag(0x0008, 0x1199);

/// A parsed `Content-Type`.
pub(crate) struct MediaType {
    /// `type/subtype`, lower case.
    pub essence: String,
    params: Vec<(String, String)>,
}

impl MediaType {
    pub fn parse(value: &str) -> Self {
        let mut it = value.split(';');
        let essence = it.next().unwrap_or("").trim().to_ascii_lowercase();
        let params = it
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| {
                (
                    k.trim().to_ascii_lowercase(),
                    v.trim().trim_matches('"').to_owned(),
                )
            })
            .collect();
        Self { essence, params }
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn is_json(&self) -> bool {
        self.essence == "application/json" || self.essence.ends_with("+json")
    }

    fn is_text(&self) -> bool {
        self.is_json()
            || self.essence.starts_with("text/")
            || self.essence.ends_with("/xml")
            || self.essence.ends_with("+xml")
            || self.essence == "application/x-www-form-urlencoded"
    }
}

/// Undoes `Content-Encoding` (listed in the order applied).
pub(crate) fn decode_content(encoding: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut data = bytes.to_vec();
    for coding in encoding.split(',').rev() {
        let coding = coding.trim().to_ascii_lowercase();
        data = match coding.as_str() {
            "" | "identity" => continue,
            "gzip" | "x-gzip" => read_capped(MultiGzDecoder::new(&data[..]))?,
            // RFC 9110 says zlib-wrapped; some servers send raw deflate.
            "deflate" => read_capped(ZlibDecoder::new(&data[..]))
                .or_else(|_| read_capped(DeflateDecoder::new(&data[..])))?,
            other => return Err(format!("content coding \"{other}\" is not supported")),
        };
    }
    Ok(data)
}

fn read_capped(r: impl Read) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    r.take(BODY_KEEP_MAX as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("content decoding failed: {e}"))?;
    if out.len() > BODY_KEEP_MAX {
        return Err("decoded body is larger than 256 MiB; not decoded".to_owned());
    }
    Ok(out)
}

/// Decodes a complete, non-multipart body (or one multipart part).
/// Returns the content and a problem, if any.
pub(crate) fn decode_single(
    content_type: Option<&str>,
    bytes: Vec<u8>,
    spill: &mut Option<Spill>,
) -> (BodyContent, Option<String>) {
    if bytes.is_empty() {
        return (BodyContent::Empty, None);
    }
    let media = content_type.map(MediaType::parse);
    let essence = media.as_ref().map(|m| m.essence.as_str());
    let sniffed_part10 = bytes.get(128..132) == Some(b"DICM");
    if essence == Some("application/dicom") || (essence.is_none() && sniffed_part10) {
        return match part10(&bytes, spill) {
            Ok(ds) => (BodyContent::Dicom(ds), None),
            Err(e) => (BodyContent::Binary, Some(e)),
        };
    }
    let json_like = media.as_ref().is_some_and(MediaType::is_json)
        || (essence.is_none() && matches!(bytes.first(), Some(b'[' | b'{')));
    if json_like && let Some(datasets) = dicom_json_count(&bytes) {
        return (
            BodyContent::DicomJson {
                json: Arc::from(bytes),
                datasets,
            },
            None,
        );
    }
    let text = match &media {
        Some(m) => m.is_text(),
        None => std::str::from_utf8(&bytes).is_ok_and(|s| !s.contains('\0')),
    };
    if text {
        let truncated = bytes.len() > TEXT_KEEP_MAX;
        let kept = &bytes[..bytes.len().min(TEXT_KEEP_MAX)];
        return (
            BodyContent::Text {
                bytes: Arc::from(kept),
                truncated,
            },
            None,
        );
    }
    (BodyContent::Binary, None)
}

/// A Part-10 instance: file meta read for the transfer syntax and UIDs,
/// the dataset parsed for its summary, the file spilled as received.
fn part10(bytes: &[u8], spill: &mut Option<Spill>) -> Result<DatasetRef, String> {
    let start = if bytes.get(128..132) == Some(b"DICM") {
        128
    } else if bytes.starts_with(b"DICM") {
        0
    } else {
        return Err("application/dicom body is not a Part-10 file (no DICM prefix)".to_owned());
    };
    let file = &bytes[start..];
    let mut rest = file;
    let meta = FileMetaTable::from_reader(&mut rest)
        .map_err(|e| format!("file meta did not parse: {e}"))?;
    let ts_uid = meta.transfer_syntax().to_owned();
    let parsed = TransferSyntaxRegistry
        .get(&ts_uid)
        .ok_or_else(|| format!("unknown transfer syntax {ts_uid}"))
        .and_then(|ts| InMemDicomObject::read_dataset_with_ts(rest, ts).map_err(|e| e.to_string()));
    let class = meta.media_storage_sop_class_uid().to_owned();
    let instance = meta.media_storage_sop_instance_uid().to_owned();
    let (mut summary, parse_error): (Vec<(Tag, String)>, _) = match &parsed {
        Ok(obj) => (
            SUMMARY_TAGS
                .iter()
                .filter_map(|&t| Some((t, obj_str(obj, t)?)))
                .collect(),
            None,
        ),
        Err(e) => (Vec::new(), Some(e.clone())),
    };
    if !summary.iter().any(|(t, _)| *t == TAG_SOP_INSTANCE) && !instance.is_empty() {
        summary.push((TAG_SOP_INSTANCE, instance.clone()));
    }
    if !class.is_empty() {
        summary.push((TAG_SOP_CLASS, class));
    }
    let len = rest.len() as u64;
    let mut storage = None;
    if let Some(spill) = spill {
        match spill.write_part10(file, len) {
            Ok(path) => storage = Some(DatasetStorage::Spilled(path)),
            Err(e) => {
                log::warn!("trace: could not spill instance {instance}: {e}; keeping it in memory")
            }
        }
    }
    Ok(DatasetRef {
        storage: storage.unwrap_or_else(|| DatasetStorage::InMemory(Arc::from(rest))),
        transfer_syntax: ts_uid,
        len,
        summary,
        parse_error,
    })
}

/// Number of datasets when `bytes` is DICOM JSON: an object, or an array
/// of objects, whose keys are all eight hex digits.
fn dicom_json_count(bytes: &[u8]) -> Option<usize> {
    let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let is_dataset = |o: &serde_json::Value| {
        o.as_object().is_some_and(|m| {
            m.keys()
                .all(|k| k.len() == 8 && k.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    };
    match &v {
        serde_json::Value::Array(items) if items.iter().all(is_dataset) => Some(items.len()),
        o if is_dataset(o) => Some(1),
        _ => None,
    }
}

/// DICOM JSON into datasets.
pub(crate) fn parse_dicom_json(json: &[u8]) -> Result<Vec<InMemDicomObject>, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let items = match v {
        serde_json::Value::Array(items) => items,
        o @ serde_json::Value::Object(_) => vec![o],
        _ => return Err("not a DICOM JSON object or array".to_owned()),
    };
    items
        .into_iter()
        .map(|item| dicom_json::from_value::<InMemDicomObject>(item).map_err(|e| e.to_string()))
        .collect()
}

/// The studies a decoded body names: from DICOM JSON datasets (QIDO-RS
/// results, metadata) and from instances.
pub(crate) fn studies_of(body: &HttpBody) -> Vec<StudySeen> {
    let mut out: Vec<StudySeen> = Vec::new();
    let mut add = |seen: StudySeen| {
        if seen.study_uid.is_empty() {
            return;
        }
        match out.iter_mut().find(|s| s.study_uid == seen.study_uid) {
            Some(s) => s.merge(&seen),
            None => out.push(seen),
        }
    };
    if let BodyContent::DicomJson { json, .. } = &body.content
        && let Ok(v) = serde_json::from_slice::<serde_json::Value>(json)
    {
        let datasets = match &v {
            serde_json::Value::Array(items) => items.iter().collect(),
            o => vec![o],
        };
        for d in datasets {
            let values = |tag: &str| -> Vec<&serde_json::Value> {
                d.get(tag)
                    .and_then(|e| e.get("Value"))
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().collect())
                    .unwrap_or_default()
            };
            let text = |tag: &str| {
                values(tag)
                    .first()
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            };
            let name = values("00100010")
                .first()
                .and_then(|v| v.get("Alphabetic"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            add(StudySeen {
                study_uid: text("0020000D").unwrap_or_default(),
                patient_name: name,
                patient_id: text("00100020"),
                modalities: ["00080061", "00080060"]
                    .iter()
                    .flat_map(|t| values(t))
                    .filter_map(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect(),
            });
        }
    }
    for d in body.instances() {
        let summary = |tag: Tag| {
            d.summary
                .iter()
                .find(|(t, _)| *t == tag)
                .map(|(_, v)| v.clone())
        };
        add(StudySeen {
            study_uid: summary(Tag(0x0020, 0x000D)).unwrap_or_default(),
            patient_name: summary(Tag(0x0010, 0x0010)),
            patient_id: summary(Tag(0x0010, 0x0020)),
            modalities: summary(Tag(0x0008, 0x0060)).into_iter().collect(),
        });
    }
    out
}

/// The Referenced / Failed SOP Sequences of a STOW-RS response.
pub(crate) fn stow_outcome(content: &BodyContent) -> Option<StowOutcome> {
    let obj = content.dicom_json()?.ok()?.into_iter().next()?;
    let list = |seq: Tag, reason: Tag| -> Vec<StowInstance> {
        obj.get(seq)
            .and_then(|e| e.items())
            .unwrap_or_default()
            .iter()
            .map(|item| StowInstance {
                sop_class: obj_str(item, TAG_REFERENCED_SOP_CLASS),
                sop_instance: obj_str(item, TAG_REFERENCED_SOP_INSTANCE),
                reason: item.get(reason).and_then(|e| e.to_int::<u16>().ok()),
            })
            .collect()
    };
    Some(StowOutcome {
        stored: list(TAG_REFERENCED_SOP_SEQUENCE, TAG_WARNING_REASON),
        failed: list(TAG_FAILED_SOP_SEQUENCE, TAG_FAILURE_REASON),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MpState {
    /// Before the first delimiter.
    Preamble,
    /// Right after a delimiter: `--` (close) or the end of its line.
    AfterDelimiter,
    Headers,
    Body,
    Done,
}

/// A `multipart/related` body, split as it arrives (RFC 2046 §5.1). Each
/// part is decoded and dropped from memory once complete.
pub(crate) struct Multipart {
    /// `CRLF--boundary`.
    delimiter: Vec<u8>,
    /// The `type` parameter: the parts' media type when they don't say.
    default_type: Option<String>,
    buf: Vec<u8>,
    state: MpState,
    part_headers: Vec<(String, String)>,
    part: Vec<u8>,
    part_len: u64,
    part_overflow: bool,
    parts: Vec<BodyPart>,
    problem: Option<String>,
}

impl Multipart {
    pub fn new(boundary: &str, default_type: Option<String>) -> Self {
        Self {
            delimiter: format!("\r\n--{boundary}").into_bytes(),
            default_type,
            // The first delimiter may open the body without a CRLF.
            buf: b"\r\n".to_vec(),
            state: MpState::Preamble,
            part_headers: Vec::new(),
            part: Vec::new(),
            part_len: 0,
            part_overflow: false,
            parts: Vec::new(),
            problem: None,
        }
    }

    pub fn push(&mut self, data: &[u8], spill: &mut Option<Spill>) {
        if self.state == MpState::Done {
            return;
        }
        self.buf.extend_from_slice(data);
        loop {
            match self.state {
                MpState::Done => {
                    self.buf.clear();
                    return;
                }
                MpState::Preamble => match find(&self.buf, &self.delimiter) {
                    Some(at) => {
                        self.buf.drain(..at + self.delimiter.len());
                        self.state = MpState::AfterDelimiter;
                    }
                    None => {
                        self.keep_tail();
                        return;
                    }
                },
                MpState::AfterDelimiter => {
                    if self.buf.len() < 2 {
                        return;
                    }
                    if self.buf.starts_with(b"--") {
                        self.state = MpState::Done;
                        continue;
                    }
                    match find(&self.buf, b"\r\n") {
                        Some(at) => {
                            self.buf.drain(..at + 2);
                            self.state = MpState::Headers;
                        }
                        None if self.buf.len() > 1024 => {
                            self.fail("malformed multipart delimiter line");
                        }
                        None => return,
                    }
                }
                MpState::Headers => {
                    if self.buf.starts_with(b"\r\n") {
                        self.buf.drain(..2);
                        self.part_headers.clear();
                        self.state = MpState::Body;
                        continue;
                    }
                    let Some(at) = find(&self.buf, b"\r\n\r\n") else {
                        if self.buf.len() > PART_HEAD_MAX {
                            self.fail("multipart part headers larger than 16 KiB");
                        }
                        return;
                    };
                    let mut hs = [httparse::EMPTY_HEADER; 64];
                    match httparse::parse_headers(&self.buf[..at + 4], &mut hs) {
                        Ok(httparse::Status::Complete((_, hs))) => {
                            self.part_headers = super::owned_headers(hs);
                            self.buf.drain(..at + 4);
                            self.state = MpState::Body;
                        }
                        _ => self.fail("multipart part headers did not parse"),
                    }
                }
                MpState::Body => match find(&self.buf, &self.delimiter) {
                    Some(at) => {
                        let rest = self.buf.split_off(at);
                        let content = std::mem::replace(&mut self.buf, rest);
                        self.take_part_bytes(&content);
                        self.buf.drain(..self.delimiter.len());
                        self.finish_part(None, spill);
                        self.state = MpState::AfterDelimiter;
                    }
                    None => {
                        // Keep what could be the start of a delimiter.
                        let keep = (self.delimiter.len() - 1).min(self.buf.len());
                        let rest = self.buf.split_off(self.buf.len() - keep);
                        let content = std::mem::replace(&mut self.buf, rest);
                        self.take_part_bytes(&content);
                        return;
                    }
                },
            }
        }
    }

    fn keep_tail(&mut self) {
        let keep = (self.delimiter.len() - 1).min(self.buf.len());
        self.buf.drain(..self.buf.len() - keep);
    }

    fn take_part_bytes(&mut self, bytes: &[u8]) {
        self.part_len += bytes.len() as u64;
        if self.part_overflow {
            return;
        }
        if self.part.len() + bytes.len() > BODY_KEEP_MAX {
            self.part_overflow = true;
            self.part = Vec::new();
        } else {
            self.part.extend_from_slice(bytes);
        }
    }

    fn finish_part(&mut self, problem: Option<String>, spill: &mut Option<Spill>) {
        let headers = std::mem::take(&mut self.part_headers);
        let bytes = std::mem::take(&mut self.part);
        let content_type = header(&headers, "content-type")
            .map(str::to_owned)
            .or_else(|| self.default_type.clone());
        let len = std::mem::take(&mut self.part_len);
        let overflow = std::mem::take(&mut self.part_overflow);
        let (content, decode_problem) = if overflow {
            (
                BodyContent::Binary,
                Some("part larger than 256 MiB; not decoded".to_owned()),
            )
        } else if problem.is_some() {
            (BodyContent::Binary, None)
        } else {
            decode_single(content_type.as_deref(), bytes, spill)
        };
        self.parts.push(BodyPart {
            headers,
            body: HttpBody {
                content_type,
                content_encoding: None,
                wire_len: len,
                len,
                content,
                problem: problem.or(decode_problem),
                studies: Vec::new(),
            },
        });
    }

    fn fail(&mut self, why: &str) {
        self.problem.get_or_insert_with(|| why.to_owned());
        self.state = MpState::Done;
        self.buf.clear();
    }

    /// Stops splitting (a capture gap): parts so far are kept.
    pub fn cut(&mut self, why: &str, spill: &mut Option<Spill>) {
        if self.state == MpState::Body {
            let held = std::mem::take(&mut self.buf);
            self.take_part_bytes(&held);
            self.finish_part(Some(why.to_owned()), spill);
        }
        self.fail(why);
    }

    /// The parts, once the body is complete.
    pub fn finish(mut self, spill: &mut Option<Spill>) -> (Vec<BodyPart>, Option<String>) {
        match self.state {
            MpState::Done => {}
            MpState::Body => self.cut("the body ended inside this part", spill),
            _ => self.fail("the body ended without the closing boundary"),
        }
        (self.parts, self.problem)
    }
}

pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    let mut from = 0;
    while let Some(p) = haystack[from..].iter().position(|&b| b == first) {
        let at = from + p;
        if haystack.len() - at < needle.len() {
            return None;
        }
        if &haystack[at..at + needle.len()] == needle {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(body: &[u8], chunk: usize) -> (Vec<BodyPart>, Option<String>) {
        let mut m = Multipart::new("XyZ", Some("text/plain".to_owned()));
        for c in body.chunks(chunk) {
            m.push(c, &mut None);
        }
        m.finish(&mut None)
    }

    #[test]
    fn multipart_split_at_any_chunk_size() {
        let body = b"preamble\r\n--XyZ\r\nContent-Type: text/plain\r\n\r\nfirst\r\n--XyZ\r\n\r\nsecond part\r\n--XyZ--\r\nepilogue";
        for chunk in [1, 2, 3, 7, 1000] {
            let (parts, problem) = split(body, chunk);
            assert_eq!(problem, None, "chunk {chunk}");
            assert_eq!(parts.len(), 2, "chunk {chunk}");
            let text = |p: &BodyPart| match &p.body.content {
                BodyContent::Text { bytes, .. } => String::from_utf8_lossy(bytes).into_owned(),
                other => panic!("{other:?}"),
            };
            assert_eq!(text(&parts[0]), "first");
            assert_eq!(text(&parts[1]), "second part");
            assert_eq!(parts[1].body.content_type.as_deref(), Some("text/plain"));
        }
    }

    #[test]
    fn multipart_without_close_is_reported() {
        let (parts, problem) = split(b"--XyZ\r\n\r\nonly", 4);
        assert_eq!(parts.len(), 1);
        assert!(parts[0].body.problem.is_some());
        assert!(problem.is_some());
    }

    #[test]
    fn media_types() {
        let m = MediaType::parse("Multipart/Related; type=\"application/dicom\"; boundary=abc");
        assert_eq!(m.essence, "multipart/related");
        assert_eq!(m.param("type"), Some("application/dicom"));
        assert_eq!(m.param("boundary"), Some("abc"));
    }

    #[test]
    fn dicom_json_detection() {
        assert_eq!(
            dicom_json_count(br#"[{"00100010":{"vr":"PN"}},{}]"#),
            Some(2)
        );
        assert_eq!(dicom_json_count(br#"{"00081199":{"vr":"SQ"}}"#), Some(1));
        assert_eq!(dicom_json_count(br#"{"error":"nope"}"#), None);
        assert_eq!(dicom_json_count(b"[]"), Some(0));
    }

    #[test]
    fn content_coding() {
        use std::io::Write;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(b"hello").unwrap();
        let bytes = gz.finish().unwrap();
        assert_eq!(decode_content("gzip", &bytes).unwrap(), b"hello");
        assert!(decode_content("br", b"x").is_err());
    }
}
