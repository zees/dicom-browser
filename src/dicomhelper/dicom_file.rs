use std::path::{Path, PathBuf};

use crate::dicomhelper::private_attributes::{lookup_private_keyword, private_creator_tag};
use dicom_core::dictionary::DataDictionary;
use dicom_core::header::Header;
use dicom_core::value::{PrimitiveValue, Value as DicomValue};
use dicom_core::{DataElement, Tag, VR};
use dicom_dictionary_std::StandardDataDictionary;
use dicom_object::mem::InMemElement;
use dicom_object::{DefaultDicomObject, InMemDicomObject};

// ---------------------------------------------------------------------------
// Tree node model
// ---------------------------------------------------------------------------

/// The document format a [`NodeValue::Embedded`] node was decoded from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedFormat {
    Xml,
    Json,
    Yaml,
}

impl EmbeddedFormat {
    /// Short label shown in place of the VR for embedded-document nodes.
    pub fn label(self) -> &'static str {
        match self {
            Self::Xml => "XML",
            Self::Json => "JSON",
            Self::Yaml => "YAML",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum NodeValue {
    /// A regular primitive attribute.
    Primitive {
        vr: String,
        multiplicity: u32,
        display: String,
    },
    /// A sequence attribute – children are SequenceItem nodes.
    Sequence { item_count: usize, display: String },
    /// A sequence item ("Item n").
    SequenceItem { index: usize },
    /// Pixel data / other non-text value.
    Other { vr: String },
    /// A node decoded from a document (XML/JSON/YAML) embedded in an attribute
    /// value. The element name, object key or `[i]` array index is carried by
    /// [`AttrNode::keyword`] (XML attributes are `@`-prefixed); `value` is the
    /// node's text content or a `{n keys}` / `[n items]` container summary.
    Embedded {
        format: EmbeddedFormat,
        value: String,
    },
}

#[derive(Debug, Clone)]
pub struct AttrNode {
    /// DICOM tag (group, element).
    pub tag: Tag,
    /// Keyword from the standard dictionary (empty if unknown).
    pub keyword: String,
    /// The rendered value/kind.
    pub value: NodeValue,
    /// Children – only populated for Sequence and SequenceItem nodes.
    pub children: Vec<AttrNode>,
    /// Whether the node is expanded in the UI.
    pub expanded: bool,
}

// ---------------------------------------------------------------------------
// Build tree from a loaded DICOM object
// ---------------------------------------------------------------------------

/// Read the Private Creator code that owns `tag`'s block from its containing
/// object (empty if there is no such element — e.g. for standard tags).
fn private_creator_of(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element(private_creator_tag(tag))
        .ok()
        .and_then(|e| e.value().to_str().ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn node_from_element(obj: &InMemDicomObject, elem: &InMemElement) -> AttrNode {
    let tag = elem.tag();
    let keyword = StandardDataDictionary
        .by_tag(tag)
        .map(|e| e.alias.to_owned())
        .or_else(|| lookup_private_keyword(tag, &private_creator_of(obj, tag)))
        .unwrap_or_default();

    match elem.value() {
        DicomValue::Sequence(seq) => {
            let items = seq.items();
            let children: Vec<AttrNode> = items
                .iter()
                .enumerate()
                .map(|(i, item_obj)| {
                    let item_children: Vec<AttrNode> = item_obj
                        .iter()
                        .map(|e| node_from_element(item_obj, e))
                        .collect();
                    AttrNode {
                        tag,
                        keyword: format!("Item {}", i + 1),
                        value: NodeValue::SequenceItem { index: i },
                        children: item_children,
                        expanded: false,
                    }
                })
                .collect();
            let display = if keyword.ends_with("CodeSequence") {
                let codes: Vec<String> = children
                    .iter()
                    .filter_map(|item| extract_code_from_item_children(&item.children))
                    .collect();
                codes.join(", ")
            } else {
                String::new()
            };
            AttrNode {
                tag,
                keyword,
                value: NodeValue::Sequence {
                    item_count: items.len(),
                    display,
                },
                children,
                expanded: false,
            }
        }
        DicomValue::Primitive(pv) => {
            let vr = format!("{}", elem.vr());
            let multiplicity = pv.multiplicity();
            let mut display = if is_bulk_binary(elem.vr(), pv) {
                bulk_summary(pv)
            } else {
                pv.to_str().into_owned()
            };
            // Some attributes carry an XML/JSON/YAML document as their value
            // (directly in a text VR, or as bytes in OB/OW/UN). When one is
            // detected, expose the decoded tree as children so it can be
            // unfolded like a sequence.
            let children = match crate::dicomhelper::embedded_decode::decode_embedded(
                elem,
                &vr,
                multiplicity,
                &display,
            ) {
                Some(doc) => {
                    display = doc.preview;
                    doc.nodes
                }
                None => vec![],
            };
            AttrNode {
                tag,
                keyword,
                value: NodeValue::Primitive {
                    vr,
                    multiplicity,
                    display,
                },
                children,
                expanded: false,
            }
        }
        DicomValue::PixelSequence(_) => {
            let vr = format!("{}", elem.vr());
            AttrNode {
                tag,
                keyword,
                value: NodeValue::Other { vr },
                children: vec![],
                expanded: false,
            }
        }
    }
}

/// Binary values above this size are summarised instead of rendered as text.
const BULK_TEXT_MAX_BYTES: usize = 64 * 1024;

/// Whether `pv` is a bulk binary payload (native Pixel Data, a large OB/OW
/// blob). Rendering one as `\`-joined decimal numbers turns a 150 MB RT Dose
/// into a ~400 MB string, built on the UI thread; nobody reads that text.
fn is_bulk_binary(vr: VR, pv: &PrimitiveValue) -> bool {
    matches!(
        vr,
        VR::OB | VR::OW | VR::OF | VR::OD | VR::OL | VR::OV | VR::UN
    ) && pv.calculate_byte_len() > BULK_TEXT_MAX_BYTES
}

/// Stand-in text for a bulk binary value: its size plus a content hash, so
/// the diff viewer, which compares `display` strings, still tells two
/// different payloads apart.
fn bulk_summary(pv: &PrimitiveValue) -> String {
    let bytes = pv.to_bytes();
    format!(
        "<Binary value: {} bytes, hash {:016x}>",
        bytes.len(),
        hash_bytes(&bytes)
    )
}

/// FNV-1a over 8-byte words: not cryptographic, but fast enough to hash a
/// multi-hundred-MB payload on the UI thread, and deterministic.
fn hash_bytes(bytes: &[u8]) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        h = (h ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(PRIME);
    }
    for b in chunks.remainder() {
        h = (h ^ u64::from(*b)).wrapping_mul(PRIME);
    }
    // Final avalanche so differences in high bits reach the whole hash.
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 33)
}

/// Extract a formatted code triple from a sequence item's children, if present.
/// Returns `(<CodeValue>, <CodingSchemeDesignator>, <CodeMeaning>)` or None when
/// CodeValue (0008,0100) is absent.
fn extract_code_from_item_children(children: &[AttrNode]) -> Option<String> {
    let find = |group: u16, element: u16| -> Option<String> {
        let tag = Tag(group, element);
        children.iter().find_map(|n| {
            if n.tag == tag
                && let NodeValue::Primitive { display, .. } = &n.value
            {
                return Some(display.trim().to_owned());
            }
            None
        })
    };
    let code_value = find(0x0008, 0x0100)?;
    let scheme = find(0x0008, 0x0102).unwrap_or_default();
    let meaning = find(0x0008, 0x0104).unwrap_or_default();
    Some(format!("({code_value}, {scheme}, {meaning})"))
}

pub fn build_tree(obj: &InMemDicomObject) -> Vec<AttrNode> {
    let mut nodes: Vec<AttrNode> = obj.iter().map(|e| node_from_element(obj, e)).collect();
    nodes.sort_by_key(|n| n.tag);
    nodes
}

// ---------------------------------------------------------------------------
// Loaded file state
// ---------------------------------------------------------------------------

pub struct DicomFileState {
    pub path: PathBuf,
    pub obj: DefaultDicomObject,
    pub tree: Vec<AttrNode>,
    pub dirty: bool,
}

impl DicomFileState {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        let obj = crate::dicomhelper::open::open_lenient(&path)?;
        Ok(Self::from_object(path, obj))
    }

    pub fn from_object(path: PathBuf, obj: DefaultDicomObject) -> Self {
        let tree = build_tree(&obj);
        Self {
            path,
            obj,
            tree,
            dirty: false,
        }
    }

    pub fn save(&mut self) -> Result<(), String> {
        self.obj
            .write_to_file(&self.path)
            .map_err(|e| e.to_string())?;
        self.dirty = false;
        Ok(())
    }

    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref().to_path_buf();
        self.obj.write_to_file(&path).map_err(|e| e.to_string())?;
        self.path = path;
        self.dirty = false;
        Ok(())
    }

    /// Update (or insert) a root-level primitive attribute.
    pub fn set_attribute(&mut self, tag: Tag, vr: VR, value: &str) -> Result<(), String> {
        let elem: InMemElement = DataElement::new(tag, vr, value.to_owned());
        self.obj.put(elem);
        self.dirty = true;
        self.refresh_tree();
        Ok(())
    }

    /// Delete a root-level attribute by tag.
    pub fn delete_attribute(&mut self, tag: Tag) -> bool {
        let removed = self.obj.remove_element(tag);
        if removed {
            self.dirty = true;
            self.refresh_tree();
        }
        removed
    }

    pub fn refresh_tree(&mut self) {
        self.tree = build_tree(&self.obj);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::PrimitiveValue;

    fn node(tree: &[AttrNode], tag: Tag) -> &AttrNode {
        tree.iter().find(|n| n.tag == tag).expect("tag present")
    }

    #[test]
    fn text_vr_xml_value_is_decoded_into_children() {
        let tag = Tag(0x0071, 0x1001);
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(
            tag,
            VR::UT,
            "<Report><Title>Hi</Title></Report>",
        ));

        let tree = build_tree(&obj);
        let n = node(&tree, tag);
        // Parent keeps its real VR but becomes expandable with the XML root.
        assert!(matches!(&n.value, NodeValue::Primitive { vr, .. } if vr == "UT"));
        assert_eq!(n.children.len(), 1);
        assert_eq!(n.children[0].keyword, "<Report>");
        assert!(matches!(
            n.children[0].value,
            NodeValue::Embedded {
                format: EmbeddedFormat::Xml,
                ..
            }
        ));
    }

    #[test]
    fn ob_bytes_xml_value_is_decoded_into_children() {
        let tag = Tag(0x0071, 0x1002);
        let xml = b"<Doc><Item>1</Item></Doc>".to_vec();
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(
            tag,
            VR::OB,
            PrimitiveValue::U8(xml.into()),
        ));

        let tree = build_tree(&obj);
        let n = node(&tree, tag);
        assert!(matches!(&n.value, NodeValue::Primitive { vr, .. } if vr == "OB"));
        assert_eq!(n.children.len(), 1);
        assert_eq!(n.children[0].keyword, "<Doc>");
        // The value preview is the decoded XML text, not the raw byte rendering.
        if let NodeValue::Primitive { display, .. } = &n.value {
            assert!(display.starts_with("<Doc>"));
        }
    }

    fn display_of(tree: &[AttrNode], tag: Tag) -> &str {
        match &node(tree, tag).value {
            NodeValue::Primitive { display, .. } => display,
            other => panic!("expected primitive, got {other:?}"),
        }
    }

    #[test]
    fn bulk_pixel_data_is_summarised_not_stringified() {
        let tag = Tag(0x7FE0, 0x0010);
        let n = 100_000usize;
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(
            tag,
            VR::OW,
            PrimitiveValue::U32(vec![7u32; n].into()),
        ));

        let tree = build_tree(&obj);
        let display = display_of(&tree, tag);
        assert!(display.starts_with(&format!("<Binary value: {} bytes", n * 4)));
        // The node still reports the real multiplicity.
        assert!(matches!(
            node(&tree, tag).value,
            NodeValue::Primitive { multiplicity, .. } if multiplicity == n as u32
        ));
    }

    #[test]
    fn bulk_summaries_differ_when_content_differs() {
        let tag = Tag(0x7FE0, 0x0010);
        let summary = |last: u8| {
            let mut bytes = vec![0u8; 200_000];
            *bytes.last_mut().unwrap() = last;
            let mut obj = InMemDicomObject::new_empty();
            obj.put(DataElement::new(tag, VR::OB, PrimitiveValue::U8(bytes.into())));
            display_of(&build_tree(&obj), tag).to_owned()
        };
        assert_eq!(summary(1), summary(1));
        assert_ne!(summary(1), summary(2));
    }

    #[test]
    fn small_binary_value_keeps_its_text_rendering() {
        let tag = Tag(0x0071, 0x1004);
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(
            tag,
            VR::OB,
            PrimitiveValue::U8(vec![1u8, 2, 3, 4].into()),
        ));

        let tree = build_tree(&obj);
        assert_eq!(display_of(&tree, tag), "1\\2\\3\\4");
    }

    #[test]
    fn non_xml_text_value_has_no_children() {
        let tag = Tag(0x0071, 0x1003);
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(tag, VR::LO, "Just a plain label"));

        let tree = build_tree(&obj);
        assert!(node(&tree, tag).children.is_empty());
    }
}
