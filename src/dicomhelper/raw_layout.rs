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
use std::ops::Range;

use dicom_core::dictionary::DataDictionary;
use dicom_core::{Tag, VR};
use dicom_dictionary_std::StandardDataDictionary;

use crate::dicomhelper::dicom_edit::AttrPath;
use dicom_dictionary_std::tags;

const IMPLICIT_VR_LE: &str = "1.2.840.10008.1.2";
const EXPLICIT_VR_BE: &str = "1.2.840.10008.1.2.2";
const DEFLATED: [&str; 2] = ["1.2.840.10008.1.2.1.99", "1.2.840.10008.1.2.4.95"];

const ITEM: (u16, u16) = (0xFFFE, 0xE000);
const ITEM_DELIM: (u16, u16) = (0xFFFE, 0xE00D);
const SEQ_DELIM: (u16, u16) = (0xFFFE, 0xE0DD);
const PIXEL_DATA: Tag = tags::PIXEL_DATA;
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

/// What a header byte is, for colouring. Value bytes have no part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Part {
    /// The 128-byte Part-10 preamble.
    Preamble,
    /// `DICM`.
    Magic,
    Tag,
    Vr,
    /// The two reserved bytes of a long-length Explicit VR header.
    Reserved,
    Length,
    /// A sequence item's tag and length.
    ItemHeader,
    /// An item or sequence delimitation item.
    Delimiter,
    /// The header of an encapsulated fragment (Basic Offset Table included).
    FragmentHeader,
}

/// The structures only a whole file has, besides element and item headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    Preamble,
    Magic,
    ItemDelimiter,
    SequenceDelimiter,
    /// The first item of encapsulated pixel data (header only).
    OffsetTable,
    /// A later fragment item (header only).
    Fragment,
}

/// A structure that is not an element, by its file position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub offset: usize,
    pub len: usize,
    pub kind: MarkKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeaderKind {
    Element { explicit_vr: bool, long: bool },
    Item,
    Mark(MarkKind),
}

#[derive(Debug, Clone, Copy)]
struct HeaderEntry {
    offset: usize,
    len: usize,
    kind: HeaderKind,
}

/// Every header the walk read — element and item headers and [`Mark`]s —
/// sorted by offset. Headers never overlap, so the part of any byte is one
/// binary search away.
#[derive(Debug, Default)]
pub struct HeaderIndex {
    entries: Vec<HeaderEntry>,
}

impl HeaderIndex {
    fn entry_at(&self, off: usize) -> Option<&HeaderEntry> {
        let i = self.entries.partition_point(|e| e.offset <= off);
        let e = self.entries.get(i.checked_sub(1)?)?;
        (off < e.offset + e.len).then_some(e)
    }

    /// The header part byte `off` belongs to; `None` for value bytes (and
    /// for anything past a scan error).
    pub fn part_at(&self, off: usize) -> Option<Part> {
        let e = self.entry_at(off)?;
        let rel = off - e.offset;
        Some(match e.kind {
            HeaderKind::Element {
                explicit_vr: true,
                long,
            } => match rel {
                0..4 => Part::Tag,
                4..6 => Part::Vr,
                6..8 if long => Part::Reserved,
                _ => Part::Length,
            },
            HeaderKind::Element {
                explicit_vr: false, ..
            } => {
                if rel < 4 {
                    Part::Tag
                } else {
                    Part::Length
                }
            }
            HeaderKind::Item => Part::ItemHeader,
            HeaderKind::Mark(MarkKind::Preamble) => Part::Preamble,
            HeaderKind::Mark(MarkKind::Magic) => Part::Magic,
            HeaderKind::Mark(MarkKind::ItemDelimiter | MarkKind::SequenceDelimiter) => {
                Part::Delimiter
            }
            HeaderKind::Mark(MarkKind::OffsetTable | MarkKind::Fragment) => Part::FragmentHeader,
        })
    }

    /// The distinct parts of the headers that overlap `range`, in [`Part`]
    /// order — what a legend for that range shows.
    pub fn parts_in(&self, range: Range<usize>) -> Vec<Part> {
        let start = self
            .entries
            .partition_point(|e| e.offset + e.len <= range.start);
        let mut parts = std::collections::BTreeSet::new();
        for e in self.entries[start..]
            .iter()
            .take_while(|e| e.offset < range.end)
        {
            let lo = e.offset.max(range.start);
            let hi = (e.offset + e.len).min(range.end);
            for off in lo..hi {
                if let Some(p) = self.part_at(off) {
                    parts.insert(p);
                }
            }
            if parts.len() == 9 {
                break;
            }
        }
        parts.into_iter().collect()
    }

    /// The non-element structures, in file order.
    pub fn marks(&self) -> impl Iterator<Item = Mark> + '_ {
        self.entries.iter().filter_map(|e| match e.kind {
            HeaderKind::Mark(kind) => Some(Mark {
                offset: e.offset,
                len: e.len,
                kind,
            }),
            _ => None,
        })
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
    /// Every header read, for colouring.
    pub headers: HeaderIndex,
    /// The value bytes of every element that is not a sequence, in file
    /// order: an encapsulated value is one range, fragments and delimiter
    /// included. These are what may be cut from received bytes.
    leaf_values: Vec<Range<usize>>,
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

    /// The path of the smallest element or item whose span holds `off`: a
    /// value byte belongs to its element, a delimiter to the item or
    /// sequence it closes; the preamble and `DICM` to nothing. Linear over
    /// the spans — meant for a click, not for every frame.
    pub fn innermost_at(&self, off: usize) -> Option<&AttrPath> {
        self.spans
            .iter()
            .filter(|(_, s)| s.offset <= off && off < s.end)
            .min_by_key(|(_, s)| s.len())
            .map(|(p, _)| p)
    }

    /// The element whose span holds `off` and that is the innermost
    /// non-item one — names a cut value.
    pub fn element_at(&self, off: usize) -> Option<(&AttrPath, &RawSpan)> {
        self.spans
            .iter()
            .filter(|(p, s)| !p.is_item() && s.offset <= off && off < s.end)
            .min_by_key(|(_, s)| s.len())
    }

    /// The value ranges of every non-sequence element, in file order.
    pub fn leaf_values(&self) -> &[Range<usize>] {
        &self.leaf_values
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
        headers: Vec::new(),
        leaf_values: Vec::new(),
    };
    let mut layout = RawLayout::default();

    let meta_start = if bytes.get(128..132) == Some(b"DICM") {
        walker.mark(0, 128, MarkKind::Preamble);
        walker.mark(128, 4, MarkKind::Magic);
        Some(132)
    } else if bytes.get(0..4) == Some(b"DICM") {
        walker.mark(0, 4, MarkKind::Magic);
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
                walker.finish(&mut layout);
                layout.error = Some(e);
                return layout;
            }
        }
    }
    layout.dataset_offset = pos;

    let ts = transfer_syntax.trim_end_matches('\0').trim();
    if DEFLATED.contains(&ts) {
        walker.finish(&mut layout);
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
    walker.finish(&mut layout);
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
    headers: Vec<HeaderEntry>,
    leaf_values: Vec<Range<usize>>,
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

    fn finish(self, layout: &mut RawLayout) {
        let mut entries = self.headers;
        entries.sort_by_key(|e| e.offset);
        layout.spans = self.spans;
        layout.headers = HeaderIndex { entries };
        layout.leaf_values = self.leaf_values;
    }

    fn mark(&mut self, offset: usize, len: usize, kind: MarkKind) {
        self.headers.push(HeaderEntry {
            offset,
            len,
            kind: HeaderKind::Mark(kind),
        });
    }

    fn element_header(&mut self, offset: usize, h: &Header) {
        self.headers.push(HeaderEntry {
            offset,
            len: h.header_len,
            kind: HeaderKind::Element {
                explicit_vr: h.vr.is_some(),
                long: h.header_len == 12,
            },
        });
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
            self.element_header(pos, &h);
            let end = self.defined_end(pos, &h)?;
            self.leaf_values.push(pos + h.header_len..end);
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
                    self.mark(pos, 8, MarkKind::ItemDelimiter);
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
        self.element_header(pos, &h);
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
        if !is_sequence {
            self.leaf_values.push(value_start..end);
        }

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
                self.mark(pos, 8, MarkKind::SequenceDelimiter);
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
            self.headers.push(HeaderEntry {
                offset: pos,
                len: 8,
                kind: HeaderKind::Item,
            });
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
        let mut first = true;
        loop {
            let tag = self.tag_at(pos, enc.big_endian)?;
            let len = self.u32_at(pos + 4, enc.big_endian)?;
            if tag == SEQ_DELIM {
                self.mark(pos, 8, MarkKind::SequenceDelimiter);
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
            let kind = if std::mem::take(&mut first) {
                MarkKind::OffsetTable
            } else {
                MarkKind::Fragment
            };
            self.mark(pos, 8, kind);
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

    const ROI_SEQ: Tag = tags::STRUCTURE_SET_ROI_SEQUENCE;
    const ROI_NAME: Tag = tags::ROI_NAME;
    const PATIENT_ID: Tag = tags::PATIENT_ID;

    fn sample() -> InMemDicomObject {
        let item = |name: &str| {
            InMemDicomObject::from_element_iter([DataElement::new(ROI_NAME, VR::LO, name)])
        };
        InMemDicomObject::from_element_iter([
            DataElement::new(tags::SOP_CLASS_UID, VR::UI, "1.2.840.10008.5.1.4.1.1.481.3"),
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
            .span(&AttrPath::element(&[], tags::TRANSFER_SYNTAX_UID))
            .unwrap();
        assert!(ts.offset >= 132 && ts.end <= layout.dataset_offset);
        assert_eq!(
            &bytes[ts.offset + ts.header_len..ts.end],
            b"1.2.840.10008.1.2.1\0"
        );
        let pid = layout.span(&AttrPath::element(&[], PATIENT_ID)).unwrap();
        assert_eq!(&bytes[pid.offset + pid.header_len..pid.end], b"PAT001");
    }

    fn part10(obj: InMemDicomObject, ts: &str) -> Vec<u8> {
        let obj = obj
            .with_meta(
                dicom_object::meta::FileMetaTableBuilder::new()
                    .transfer_syntax(ts)
                    .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.2")
                    .media_storage_sop_instance_uid("1.2.3"),
            )
            .unwrap();
        let mut bytes = Vec::new();
        obj.write_all(&mut bytes).unwrap();
        bytes
    }

    /// An undefined-length sequence (one undefined-length item) and
    /// encapsulated pixel data with a Basic Offset Table and two fragments.
    fn undefined_lengths() -> InMemDicomObject {
        use dicom_core::Length;
        use dicom_core::value::PixelFragmentSequence;
        let item = InMemDicomObject::from_element_iter([DataElement::new(ROI_NAME, VR::LO, "PTV")]);
        // dicom-rs writes the item with an undefined length as well.
        let seq = DataSetSequence::new(vec![item], Length::UNDEFINED);
        InMemDicomObject::from_element_iter([
            DataElement::new(PATIENT_ID, VR::LO, "PAT001"),
            DataElement::new(ROI_SEQ, VR::SQ, Value::from(seq)),
            DataElement::new(
                PIXEL_DATA,
                VR::OB,
                Value::from(PixelFragmentSequence::new(
                    vec![0u32, 4],
                    vec![vec![1u8, 2, 3, 4], vec![5u8, 6, 7, 8]],
                )),
            ),
        ])
    }

    #[test]
    fn marks_cover_preamble_magic_delimiters_and_fragments() {
        for ts in ["1.2.840.10008.1.2.1", "1.2.840.10008.1.2.4.50"] {
            let bytes = part10(undefined_lengths(), ts);
            let layout = scan(&bytes, ts);
            assert!(layout.error.is_none(), "{ts}: {:?}", layout.error);
            let marks: Vec<Mark> = layout.headers.marks().collect();
            let kinds: Vec<MarkKind> = marks.iter().map(|m| m.kind).collect();
            assert_eq!(
                kinds,
                [
                    MarkKind::Preamble,
                    MarkKind::Magic,
                    MarkKind::ItemDelimiter,
                    MarkKind::SequenceDelimiter,
                    MarkKind::OffsetTable,
                    MarkKind::Fragment,
                    MarkKind::Fragment,
                    MarkKind::SequenceDelimiter,
                ],
                "{ts}"
            );
            // Every mark sits on the bytes it names.
            for m in &marks {
                let at = &bytes[m.offset..m.offset + m.len];
                match m.kind {
                    MarkKind::Magic => assert_eq!(at, b"DICM"),
                    MarkKind::ItemDelimiter => assert_eq!(at[..4], [0xFE, 0xFF, 0x0D, 0xE0]),
                    MarkKind::SequenceDelimiter => {
                        assert_eq!(at[..4], [0xFE, 0xFF, 0xDD, 0xE0])
                    }
                    MarkKind::OffsetTable | MarkKind::Fragment => {
                        assert_eq!(at[..4], [0xFE, 0xFF, 0x00, 0xE0])
                    }
                    MarkKind::Preamble => assert_eq!(m.len, 128),
                }
            }
            let pixel = layout.span(&AttrPath::element(&[], PIXEL_DATA)).unwrap();
            assert_eq!(pixel.end, bytes.len());
            assert_eq!(
                layout.leaf_values().last(),
                Some(&(pixel.offset + 12..pixel.end))
            );
        }
    }

    #[test]
    fn every_header_byte_has_its_part() {
        let ts = "1.2.840.10008.1.2.1";
        let bytes = part10(undefined_lengths(), ts);
        let layout = scan(&bytes, ts);
        let h = &layout.headers;
        assert_eq!(h.part_at(0), Some(Part::Preamble));
        assert_eq!(h.part_at(127), Some(Part::Preamble));
        assert_eq!(h.part_at(128), Some(Part::Magic));
        assert_eq!(h.part_at(131), Some(Part::Magic));

        // PatientID: short Explicit VR header.
        let pid = layout.span(&AttrPath::element(&[], PATIENT_ID)).unwrap();
        let parts: Vec<_> = (pid.offset..pid.offset + 8).map(|o| h.part_at(o)).collect();
        use Part::*;
        assert_eq!(
            parts,
            [Tag, Tag, Tag, Tag, Vr, Vr, Length, Length].map(Some)
        );
        assert_eq!(h.part_at(pid.offset + 8), None, "value byte");

        // The sequence: long header with reserved bytes, then an item.
        let seq = layout.span(&AttrPath::element(&[], ROI_SEQ)).unwrap();
        let parts: Vec<_> = (seq.offset..seq.offset + 12)
            .map(|o| h.part_at(o))
            .collect();
        assert_eq!(
            parts,
            [
                Tag, Tag, Tag, Tag, Vr, Vr, Reserved, Reserved, Length, Length, Length, Length
            ]
            .map(Some)
        );
        let item = layout.span(&AttrPath::item(&[], ROI_SEQ, 0)).unwrap();
        for o in item.offset..item.offset + 8 {
            assert_eq!(h.part_at(o), Some(ItemHeader));
        }
        for o in item.end - 8..item.end {
            assert_eq!(h.part_at(o), Some(Delimiter));
        }
        for o in seq.end - 8..seq.end {
            assert_eq!(h.part_at(o), Some(Delimiter));
        }

        // Fragments: header coloured, payload not.
        let pixel = layout.span(&AttrPath::element(&[], PIXEL_DATA)).unwrap();
        let bot = pixel.offset + 12;
        assert_eq!(h.part_at(bot), Some(FragmentHeader));
        assert_eq!(h.part_at(bot + 7), Some(FragmentHeader));
        assert_eq!(h.part_at(bot + 8), None);
        assert_eq!(
            h.parts_in(0..bytes.len()),
            [
                Preamble,
                Magic,
                Tag,
                Vr,
                Reserved,
                Length,
                ItemHeader,
                Delimiter,
                FragmentHeader
            ]
        );
        assert_eq!(h.parts_in(pid.offset..pid.end), [Tag, Vr, Length]);
    }

    #[test]
    fn implicit_vr_headers_are_tag_and_length() {
        let bytes = encode(&sample(), IMPLICIT_VR_LE);
        let layout = scan(&bytes, IMPLICIT_VR_LE);
        let pid = layout.span(&AttrPath::element(&[], PATIENT_ID)).unwrap();
        let parts: Vec<_> = (pid.offset..pid.offset + 8)
            .map(|o| layout.headers.part_at(o))
            .collect();
        use Part::*;
        assert_eq!(
            parts,
            [Tag, Tag, Tag, Tag, Length, Length, Length, Length].map(Some)
        );
        // No preamble or DICM without a meta group.
        assert!(
            layout
                .headers
                .marks()
                .all(|m| !matches!(m.kind, MarkKind::Preamble | MarkKind::Magic))
        );
    }

    #[test]
    fn a_byte_belongs_to_the_innermost_element() {
        let ts = "1.2.840.10008.1.2.1";
        let bytes = part10(undefined_lengths(), ts);
        let layout = scan(&bytes, ts);
        let name_path = AttrPath::element(&[(ROI_SEQ, 0)], ROI_NAME);
        let name = layout.span(&name_path).unwrap();
        assert_eq!(layout.innermost_at(name.offset + 9), Some(&name_path));
        // The item's delimiter belongs to the item, the sequence's to the
        // sequence.
        let item = layout.span(&AttrPath::item(&[], ROI_SEQ, 0)).unwrap();
        assert_eq!(
            layout.innermost_at(item.end - 1),
            Some(&AttrPath::item(&[], ROI_SEQ, 0))
        );
        let seq = layout.span(&AttrPath::element(&[], ROI_SEQ)).unwrap();
        assert_eq!(
            layout.innermost_at(seq.end - 1),
            Some(&AttrPath::element(&[], ROI_SEQ))
        );
        assert_eq!(layout.innermost_at(5), None, "preamble");
        assert_eq!(layout.innermost_at(129), None, "DICM");
        assert_eq!(
            layout.element_at(item.offset + 2).map(|(p, _)| p),
            Some(&AttrPath::element(&[], ROI_SEQ))
        );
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
                .span(&AttrPath::element(&[], tags::SOP_CLASS_UID))
                .is_some()
        );
    }
}
