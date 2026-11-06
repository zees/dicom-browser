//! Byte layout of a DICOM file: where every element sits in the file.
//!
//! dicom-rs parses a file into an in-memory object and forgets where each
//! element came from. The attribute editor's *Hex* view needs the opposite:
//! the exact, uninterpreted bytes of one element as stored on disk. This
//! module walks the raw bytes itself — tag, VR, length, skip the value — and
//! records each element's span under the same [`AttrPath`] the attribute tree
//! uses, so a tree row maps straight to its bytes.
//!
//! The walker only reads headers; values are never decoded (no character
//! set, no byte swapping, no padding trimmed). It is deliberately strict
//! about structure: the first byte sequence it cannot make sense of stops
//! the walk and is reported with its offset, which is often exactly what one
//! is looking for when another toolkit rejects the file. Elements before that
//! point keep their spans.

use std::collections::HashMap;

use dicom_core::dictionary::DataDictionary;
use dicom_core::{Tag, VR};
use dicom_dictionary_std::StandardDataDictionary;

use crate::dicomhelper::dicom_edit::AttrPath;

const IMPLICIT_VR_LE: &str = "1.2.840.10008.1.2";
const EXPLICIT_VR_BE: &str = "1.2.840.10008.1.2.2";
const DEFLATED: [&str; 2] = ["1.2.840.10008.1.2.1.99", "1.2.840.10008.1.2.4.95"];

const ITEM: (u16, u16) = (0xFFFE, 0xE000);
const ITEM_DELIM: (u16, u16) = (0xFFFE, 0xE00D);
const SEQ_DELIM: (u16, u16) = (0xFFFE, 0xE0DD);
const PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const UNDEFINED: u32 = u32::MAX;

/// How the bytes of a data set are encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Encoding {
    pub explicit_vr: bool,
    pub big_endian: bool,
}

impl Encoding {
    const EXPLICIT_LE: Self = Self {
        explicit_vr: true,
        big_endian: false,
    };
    const IMPLICIT_LE: Self = Self {
        explicit_vr: false,
        big_endian: false,
    };

    pub fn label(self) -> &'static str {
        match (self.explicit_vr, self.big_endian) {
            (true, false) => "Explicit VR Little Endian",
            (false, false) => "Implicit VR Little Endian",
            (true, true) => "Explicit VR Big Endian",
            (false, true) => "Implicit VR Big Endian",
        }
    }
}

/// Where one element (or sequence item) sits in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSpan {
    /// File offset of the element's first byte (its tag).
    pub offset: usize,
    /// Bytes of tag, VR, reserved bytes and length field.
    pub header_len: usize,
    /// The VR as written, in Explicit VR. `None` in Implicit VR and for
    /// items, which carry none.
    pub vr: Option<[u8; 2]>,
    /// The value length field as written; `u32::MAX` is *undefined length*.
    pub length_field: u32,
    /// File offset one past the element's last byte — for an undefined
    /// length, past its delimitation item.
    pub end: usize,
    pub encoding: Encoding,
}

impl RawSpan {
    pub fn len(&self) -> usize {
        self.end - self.offset
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn undefined_length(&self) -> bool {
        self.length_field == UNDEFINED
    }
}

/// The walk's result: every element found, and why the walk stopped early,
/// if it did.
#[derive(Debug, Default)]
pub struct RawLayout {
    spans: HashMap<AttrPath, RawSpan>,
    /// File offset of the data set's first element.
    pub dataset_offset: usize,
    /// `(file offset, message)` of the first structure the walker could not
    /// read. Spans before it are valid.
    pub error: Option<(usize, String)>,
}

impl RawLayout {
    /// The span of the element or item at `path`. File meta elements are
    /// found under a root path with their group-0002 tag.
    pub fn span(&self, path: &AttrPath) -> Option<&RawSpan> {
        self.spans.get(path)
    }

    pub fn len(&self) -> usize {
        self.spans.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
}

/// Walk `bytes`, a whole file as stored, whose data set is encoded in
/// `transfer_syntax` (the UID dicom-rs read it with). Accepts the shapes
/// `open::open_lenient` does: a Part-10 file with or without preamble, and a
/// bare data set without file meta group.
pub fn scan(bytes: &[u8], transfer_syntax: &str) -> RawLayout {
    let mut walker = Walker {
        b: bytes,
        spans: HashMap::new(),
    };
    let mut layout = RawLayout::default();

    let meta_start = if bytes.get(128..132) == Some(b"DICM") {
        Some(132)
    } else if bytes.get(0..4) == Some(b"DICM") {
        Some(4)
    } else if bytes.get(0..2) == Some(&[0x02, 0x00]) {
        Some(0)
    } else {
        None
    };

    let mut pos = 0;
    if let Some(start) = meta_start {
        match walker.meta_group(start) {
            Ok(end) => pos = end,
            Err(e) => {
                layout.spans = walker.spans;
                layout.error = Some(e);
                return layout;
            }
        }
    }
    layout.dataset_offset = pos;

    let ts = transfer_syntax.trim_end_matches('\0').trim();
    if DEFLATED.contains(&ts) {
        layout.spans = walker.spans;
        layout.error = Some((
            pos,
            "The data set is deflate-compressed: its elements have no byte \
             positions in the file."
                .to_owned(),
        ));
        return layout;
    }
    let enc = match ts {
        IMPLICIT_VR_LE => Encoding::IMPLICIT_LE,
        EXPLICIT_VR_BE => Encoding {
            explicit_vr: true,
            big_endian: true,
        },
        _ => Encoding::EXPLICIT_LE,
    };

    if let Err(e) = walker.dataset(pos, Until::Eof, enc, &[]) {
        layout.error = Some(e);
    }
    layout.spans = walker.spans;
    layout
}

/// Where a data set ends.
#[derive(Debug, Clone, Copy)]
enum Until {
    Eof,
    Offset(usize),
    ItemDelimiter,
}

type WalkResult<T> = Result<T, (usize, String)>;

struct Walker<'a> {
    b: &'a [u8],
    spans: HashMap<AttrPath, RawSpan>,
}

/// An element header as read.
struct Header {
    group: u16,
    element: u16,
    vr: Option<[u8; 2]>,
    length: u32,
    header_len: usize,
}

impl Walker<'_> {
    fn u16_at(&self, pos: usize, big: bool) -> WalkResult<u16> {
        let s = self.need(pos, 2)?;
        let a = [s[0], s[1]];
        Ok(if big {
            u16::from_be_bytes(a)
        } else {
            u16::from_le_bytes(a)
        })
    }

    fn u32_at(&self, pos: usize, big: bool) -> WalkResult<u32> {
        let s = self.need(pos, 4)?;
        let a = [s[0], s[1], s[2], s[3]];
        Ok(if big {
            u32::from_be_bytes(a)
        } else {
            u32::from_le_bytes(a)
        })
    }

    fn need(&self, pos: usize, n: usize) -> WalkResult<&[u8]> {
        self.b.get(pos..pos + n).ok_or_else(|| {
            (
                pos,
                format!(
                    "File ends inside a header: {n} bytes needed at offset 0x{pos:X}, \
                     {} left.",
                    self.b.len().saturating_sub(pos)
                ),
            )
        })
    }

    fn record(&mut self, path: AttrPath, span: RawSpan) {
        // A duplicate tag keeps its first occurrence, as a path can name one.
        self.spans.entry(path).or_insert(span);
    }

    fn tag_at(&self, pos: usize, big: bool) -> WalkResult<(u16, u16)> {
        Ok((self.u16_at(pos, big)?, self.u16_at(pos + 2, big)?))
    }

    fn header(&self, pos: usize, enc: Encoding) -> WalkResult<Header> {
        let big = enc.big_endian;
        let (group, element) = self.tag_at(pos, big)?;
        // Items and delimiters carry no VR in any encoding.
        if !enc.explicit_vr || group == 0xFFFE {
            return Ok(Header {
                group,
                element,
                vr: None,
                length: self.u32_at(pos + 4, big)?,
                header_len: 8,
            });
        }
        let s = self.need(pos + 4, 2)?;
        let vr = [s[0], s[1]];
        let Some(parsed) = vr_of(vr) else {
            return Err((
                pos + 4,
                format!(
                    "({group:04X},{element:04X}): bytes {:02X} {:02X} at offset 0x{:X} \
                     are not a VR (Explicit VR expected).",
                    vr[0],
                    vr[1],
                    pos + 4
                ),
            ));
        };
        let (length, header_len) = if has_long_length(parsed) {
            (self.u32_at(pos + 8, big)?, 12)
        } else {
            (u32::from(self.u16_at(pos + 6, big)?), 8)
        };
        Ok(Header {
            group,
            element,
            vr: Some(vr),
            length,
            header_len,
        })
    }

    /// The file meta group: Explicit VR Little Endian, group 0002, starting
    /// at `pos`. Returns the offset after it.
    fn meta_group(&mut self, mut pos: usize) -> WalkResult<usize> {
        let enc = Encoding::EXPLICIT_LE;
        while pos + 4 <= self.b.len() && self.u16_at(pos, false)? == 0x0002 {
            let h = self.header(pos, enc)?;
            let end = self.defined_end(pos, &h)?;
            let tag = Tag(h.group, h.element);
            self.record(
                AttrPath::element(&[], tag),
                RawSpan {
                    offset: pos,
                    header_len: h.header_len,
                    vr: h.vr,
                    length_field: h.length,
                    end,
                    encoding: enc,
                },
            );
            pos = end;
        }
        Ok(pos)
    }

    /// End of a defined-length value, checked against the file size.
    fn defined_end(&self, pos: usize, h: &Header) -> WalkResult<usize> {
        if h.length == UNDEFINED {
            return Err((
                pos,
                format!(
                    "({:04X},{:04X}) has an undefined length where none is allowed.",
                    h.group, h.element
                ),
            ));
        }
        let start = pos + h.header_len;
        let end = start + h.length as usize;
        if end > self.b.len() {
            return Err((
                pos,
                format!(
                    "({:04X},{:04X}) at offset 0x{pos:X} declares a value length of {} \
                     bytes, but only {} bytes are left in the file.",
                    h.group,
                    h.element,
                    h.length,
                    self.b.len().saturating_sub(start)
                ),
            ));
        }
        Ok(end)
    }

    /// Walk one data set starting at `pos`; returns the offset after it
    /// (after its item delimiter, for an undefined-length item).
    fn dataset(
        &mut self,
        mut pos: usize,
        until: Until,
        enc: Encoding,
        chain: &[(Tag, usize)],
    ) -> WalkResult<usize> {
        loop {
            match until {
                Until::Eof if pos >= self.b.len() => return Ok(pos),
                Until::Offset(end) if pos == end => return Ok(pos),
                Until::Offset(end) if pos > end => {
                    return Err((
                        end,
                        format!(
                            "An element runs past the end of its item (item ends at \
                             offset 0x{end:X}, element ends at 0x{pos:X})."
                        ),
                    ));
                }
                Until::ItemDelimiter if pos >= self.b.len() => {
                    return Err((
                        pos,
                        "File ends inside an undefined-length item (no item \
                         delimiter)."
                            .to_owned(),
                    ));
                }
                _ => {}
            }

            let tag = self.tag_at(pos, enc.big_endian)?;
            if tag == ITEM_DELIM {
                if matches!(until, Until::ItemDelimiter) {
                    return Ok(pos + 8);
                }
                return Err((
                    pos,
                    format!(
                        "Item delimiter (FFFE,E00D) at offset 0x{pos:X} outside an undefined-length item."
                    ),
                ));
            }
            if tag.0 == 0xFFFE {
                return Err((
                    pos,
                    format!(
                        "Unexpected ({:04X},{:04X}) at offset 0x{pos:X}: an item or delimiter \
                         where a data element is expected.",
                        tag.0, tag.1
                    ),
                ));
            }
            pos = self.element(pos, enc, chain)?;
        }
    }

    /// Walk the element at `pos`, recording it (and its items); returns the
    /// offset after it.
    fn element(&mut self, pos: usize, enc: Encoding, chain: &[(Tag, usize)]) -> WalkResult<usize> {
        let h = self.header(pos, enc)?;
        let tag = Tag(h.group, h.element);
        let value_start = pos + h.header_len;
        let undefined = h.length == UNDEFINED;
        let vr = h.vr.and_then(vr_of);

        let is_sequence = match vr {
            Some(VR::SQ) => true,
            // PS3.5 6.2.2: an undefined-length UN is a sequence in Implicit VR.
            Some(VR::UN) => undefined,
            Some(_) => false,
            None => {
                (undefined && tag != PIXEL_DATA)
                    || StandardDataDictionary
                        .by_tag(tag)
                        .is_some_and(|e| e.vr.relaxed() == VR::SQ)
            }
        };

        let end = if is_sequence {
            let items_enc = if vr == Some(VR::UN) {
                Encoding::IMPLICIT_LE
            } else {
                enc
            };
            self.sequence(value_start, &h, items_enc, chain, tag)?
        } else if undefined {
            self.fragments(value_start, enc, tag)?
        } else {
            self.defined_end(pos, &h)?
        };

        self.record(
            AttrPath::element(chain, tag),
            RawSpan {
                offset: pos,
                header_len: h.header_len,
                vr: h.vr,
                length_field: h.length,
                end,
                encoding: enc,
            },
        );
        Ok(end)
    }

    /// The items of sequence `seq`, whose value starts at `pos`.
    fn sequence(
        &mut self,
        mut pos: usize,
        h: &Header,
        enc: Encoding,
        chain: &[(Tag, usize)],
        seq: Tag,
    ) -> WalkResult<usize> {
        let undefined = h.length == UNDEFINED;
        let seq_end = if undefined {
            None
        } else {
            Some(self.defined_end(pos - h.header_len, h)?)
        };
        let mut index = 0;
        loop {
            if let Some(end) = seq_end {
                if pos == end {
                    return Ok(pos);
                }
                if pos > end {
                    return Err((
                        end,
                        format!(
                            "Items of ({:04X},{:04X}) run past the sequence's end at \
                             offset 0x{end:X}.",
                            seq.group(),
                            seq.element()
                        ),
                    ));
                }
            }
            let tag = self.tag_at(pos, enc.big_endian)?;
            if tag == SEQ_DELIM && undefined {
                return Ok(pos + 8);
            }
            if tag != ITEM {
                return Err((
                    pos,
                    format!(
                        "Sequence ({:04X},{:04X}): expected an item (FFFE,E000) at offset \
                         0x{pos:X}, found ({:04X},{:04X}).",
                        seq.group(),
                        seq.element(),
                        tag.0,
                        tag.1
                    ),
                ));
            }
            let len = self.u32_at(pos + 4, enc.big_endian)?;
            let content = pos + 8;
            let mut item_chain = chain.to_vec();
            item_chain.push((seq, index));
            let until = if len == UNDEFINED {
                Until::ItemDelimiter
            } else {
                let end = content + len as usize;
                if end > self.b.len() {
                    return Err((
                        pos,
                        format!(
                            "Item {} of ({:04X},{:04X}) at offset 0x{pos:X} declares {len} \
                             bytes, but only {} are left in the file.",
                            index + 1,
                            seq.group(),
                            seq.element(),
                            self.b.len().saturating_sub(content)
                        ),
                    ));
                }
                Until::Offset(end)
            };
            let item_end = self.dataset(content, until, enc, &item_chain)?;
            self.record(
                AttrPath::item(chain, seq, index),
                RawSpan {
                    offset: pos,
                    header_len: 8,
                    vr: None,
                    length_field: len,
                    end: item_end,
                    encoding: enc,
                },
            );
            pos = item_end;
            index += 1;
        }
    }

    /// The fragments of an undefined-length non-sequence value
    /// (encapsulated pixel data); returns the offset after the sequence
    /// delimiter.
    fn fragments(&mut self, mut pos: usize, enc: Encoding, owner: Tag) -> WalkResult<usize> {
        loop {
            let tag = self.tag_at(pos, enc.big_endian)?;
            let len = self.u32_at(pos + 4, enc.big_endian)?;
            if tag == SEQ_DELIM {
                return Ok(pos + 8);
            }
            if tag != ITEM || len == UNDEFINED {
                return Err((
                    pos,
                    format!(
                        "Encapsulated ({:04X},{:04X}): expected a fragment item at offset \
                         0x{pos:X}, found ({:04X},{:04X}).",
                        owner.group(),
                        owner.element(),
                        tag.0,
                        tag.1
                    ),
                ));
            }
            let end = pos + 8 + len as usize;
            if end > self.b.len() {
                return Err((
                    pos,
                    format!(
                        "Fragment at offset 0x{pos:X} declares {len} bytes, but only {} \
                         are left in the file.",
                        self.b.len().saturating_sub(pos + 8)
                    ),
                ));
            }
            pos = end;
        }
    }
}

fn vr_of(bytes: [u8; 2]) -> Option<VR> {
    std::str::from_utf8(&bytes).ok()?.parse().ok()
}

/// PS3.5 7.1.2: these VRs carry two reserved bytes and a 32-bit length.
fn has_long_length(vr: VR) -> bool {
    use VR::*;
    matches!(
        vr,
        OB | OD | OF | OL | OV | OW | SQ | SV | UC | UN | UR | UT | UV
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::{DataSetSequence, Value};
    use dicom_core::{DataElement, PrimitiveValue};
    use dicom_object::InMemDicomObject;
    use dicom_transfer_syntax_registry::{TransferSyntaxIndex, TransferSyntaxRegistry};

    const ROI_SEQ: Tag = Tag(0x3006, 0x0020);
    const ROI_NAME: Tag = Tag(0x3006, 0x0026);
    const PATIENT_ID: Tag = Tag(0x0010, 0x0020);

    fn sample() -> InMemDicomObject {
        let item = |name: &str| {
            InMemDicomObject::from_element_iter([DataElement::new(ROI_NAME, VR::LO, name)])
        };
        InMemDicomObject::from_element_iter([
            DataElement::new(Tag(0x0008, 0x0016), VR::UI, "1.2.840.10008.5.1.4.1.1.481.3"),
            DataElement::new(PATIENT_ID, VR::LO, "PAT001"),
            DataElement::new(
                ROI_SEQ,
                VR::SQ,
                Value::from(DataSetSequence::from(vec![item("PTV"), item("Bladder")])),
            ),
            DataElement::new(
                Tag(0x0029, 0x1010),
                VR::OB,
                PrimitiveValue::from(vec![1u8, 2, 3, 4]),
            ),
        ])
    }

    fn encode(obj: &InMemDicomObject, ts: &str) -> Vec<u8> {
        let ts = TransferSyntaxRegistry.get(ts).unwrap();
        let mut out = Vec::new();
        obj.write_dataset_with_ts(&mut out, ts).unwrap();
        out
    }

    #[test]
    fn spans_cover_exactly_the_written_bytes_in_every_encoding() {
        for ts in [IMPLICIT_VR_LE, "1.2.840.10008.1.2.1", EXPLICIT_VR_BE] {
            let bytes = encode(&sample(), ts);
            let layout = scan(&bytes, ts);
            assert!(layout.error.is_none(), "{ts}: {:?}", layout.error);

            let pid = layout.span(&AttrPath::element(&[], PATIENT_ID)).unwrap();
            let value = &bytes[pid.offset + pid.header_len..pid.end];
            assert_eq!(value, b"PAT001", "{ts}");

            let name = layout
                .span(&AttrPath::element(&[(ROI_SEQ, 1)], ROI_NAME))
                .unwrap();
            assert_eq!(&bytes[name.offset + name.header_len..name.end], b"Bladder ");

            let item = layout.span(&AttrPath::item(&[], ROI_SEQ, 1)).unwrap();
            assert!(item.offset < name.offset && name.end <= item.end);

            let ob = layout
                .span(&AttrPath::element(&[], Tag(0x0029, 0x1010)))
                .unwrap();
            assert_eq!(&bytes[ob.end - 4..ob.end], &[1, 2, 3, 4]);
            // The last element (in tag order) ends the file.
            let seq = layout.span(&AttrPath::element(&[], ROI_SEQ)).unwrap();
            assert_eq!(seq.end, bytes.len(), "{ts}");
        }
    }

    #[test]
    fn a_part10_file_is_found_after_its_meta_group() {
        let obj = sample()
            .with_meta(
                dicom_object::meta::FileMetaTableBuilder::new()
                    .transfer_syntax("1.2.840.10008.1.2.1")
                    .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.481.3")
                    .media_storage_sop_instance_uid("1.2.3"),
            )
            .unwrap();
        let mut bytes = Vec::new();
        obj.write_all(&mut bytes).unwrap();
        let layout = scan(&bytes, "1.2.840.10008.1.2.1");
        assert!(layout.error.is_none(), "{:?}", layout.error);
        assert!(layout.dataset_offset > 132);
        let ts = layout
            .span(&AttrPath::element(&[], Tag(0x0002, 0x0010)))
            .unwrap();
        assert!(ts.offset >= 132 && ts.end <= layout.dataset_offset);
        assert_eq!(
            &bytes[ts.offset + ts.header_len..ts.end],
            b"1.2.840.10008.1.2.1\0"
        );
        let pid = layout.span(&AttrPath::element(&[], PATIENT_ID)).unwrap();
        assert_eq!(&bytes[pid.offset + pid.header_len..pid.end], b"PAT001");
    }

    #[test]
    fn a_length_beyond_the_file_is_reported_with_its_offset() {
        let mut bytes = encode(&sample(), "1.2.840.10008.1.2.1");
        let layout = scan(&bytes, "1.2.840.10008.1.2.1");
        let pid = layout
            .span(&AttrPath::element(&[], PATIENT_ID))
            .unwrap()
            .clone();
        // Patch PatientID's 16-bit length to something huge.
        bytes[pid.offset + 6] = 0xFF;
        bytes[pid.offset + 7] = 0x7F;
        let broken = scan(&bytes, "1.2.840.10008.1.2.1");
        let (offset, msg) = broken.error.as_ref().expect("walk must stop");
        assert_eq!(*offset, pid.offset);
        assert!(msg.contains("(0010,0020)"), "{msg}");
        // Elements before the damage keep their spans.
        assert!(
            broken
                .span(&AttrPath::element(&[], Tag(0x0008, 0x0016)))
                .is_some()
        );
    }
}
