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

mod retrieve;
mod store;
#[cfg(test)]
mod tests;

use dicom_core::Tag;
use dicom_core::ops::{AttributeSelector, AttributeSelectorStep};
use dicom_dictionary_std::uids;
use serde_json::{Map, Value};

pub(super) use retrieve::{
    BulkPart, BulkRef, BulkValue, assemble, bulk_value_from_parts, prepare_metadata,
    query_answer_object,
};
pub(super) use store::encode_stow_json;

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
