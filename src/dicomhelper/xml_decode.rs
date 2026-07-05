//! Detection and decoding of XML embedded in DICOM attribute values.
//!
//! Some DICOM attributes carry an XML document as their value — either directly
//! in a text VR (e.g. `LT`, `ST`, `UT`, `UC`) or as raw bytes in a binary VR
//! (`OB`, `OW`, `UN`). When such a value is a complete, well-formed XML document
//! this module turns it into a tree of [`AttrNode`]s so the Attribute Viewer can
//! unfold it like a sequence — showing XML element/attribute names and values in
//! place of DICOM tags.

use dicom_core::Tag;
use dicom_core::header::Header;
use dicom_object::mem::InMemElement;

use super::dicom_file::{AttrNode, NodeValue};

/// Placeholder tag for synthetic XML nodes. XML nodes are identified by their
/// [`NodeValue::Xml`] value, never by this tag, so the concrete value does not
/// matter — the UI blanks the Tag column for them.
const XML_NODE_TAG: Tag = Tag(0x0000, 0x0000);

/// Upper bound on the payload we will try to interpret as XML. XML carried in an
/// attribute is small; the cap keeps us from validating/parsing bulk binary
/// values (overlays, LUTs, pixel data) that cannot be relevant XML.
const MAX_XML_BYTES: usize = 8 * 1024 * 1024;

/// The XML tree decoded from an attribute value.
pub struct XmlDecode {
    /// A single root-element node whose descendants are the XML tree.
    pub nodes: Vec<AttrNode>,
    /// The canonical XML text, used as the parent attribute's value preview.
    pub preview: String,
}

/// Try to decode embedded XML from a DICOM element.
///
/// `vr` is the element's VR string, `multiplicity` its value multiplicity and
/// `display` its text rendering (as produced by `PrimitiveValue::to_str`).
/// Returns the decoded XML tree when — and only when — the value is a complete,
/// well-formed XML document; returns `None` otherwise.
pub fn decode_embedded_xml(
    elem: &InMemElement,
    vr: &str,
    multiplicity: u32,
    display: &str,
) -> Option<XmlDecode> {
    // Text VRs: the rendered value already is the (candidate) XML string.
    if display.len() <= MAX_XML_BYTES
        && display.trim_start().starts_with('<')
        && let Some(nodes) = xml_nodes_from_str(display)
    {
        return Some(XmlDecode {
            nodes,
            preview: display.to_owned(),
        });
    }

    // Binary VRs: interpret the raw bytes as text, then parse.
    if matches!(vr, "OB" | "OW" | "UN") {
        // Never treat bulk pixel data as XML.
        if elem.tag() == Tag(0x7FE0, 0x0010) {
            return None;
        }
        // Estimate the byte length from the multiplicity and skip oversized
        // values before the (potentially allocating) `to_bytes` conversion.
        let bytes_per_elem = if vr == "OW" { 2 } else { 1 };
        if (multiplicity as usize).saturating_mul(bytes_per_elem) > MAX_XML_BYTES {
            return None;
        }
        let bytes = elem.to_bytes().ok()?;
        if !looks_like_xml_start(&bytes) {
            return None;
        }
        let text = decode_text(&bytes)?;
        let nodes = xml_nodes_from_str(&text)?;
        return Some(XmlDecode {
            nodes,
            preview: text,
        });
    }

    None
}

/// Parse `text` as a whole XML document and convert it to attribute nodes.
/// Returns `None` if the text is not well-formed XML.
fn xml_nodes_from_str(text: &str) -> Option<Vec<AttrNode>> {
    let trimmed = text.trim();
    if !trimmed.starts_with('<') {
        return None;
    }
    let doc = roxmltree::Document::parse(trimmed).ok()?;
    Some(vec![node_from_xml(doc.root_element())])
}

/// Recursively convert a roxmltree element into an [`AttrNode`]. XML attributes
/// become `@name` child rows; child elements are converted recursively; the
/// element's own direct text becomes the node's value.
fn node_from_xml(node: roxmltree::Node) -> AttrNode {
    let mut children: Vec<AttrNode> = Vec::new();

    for attr in node.attributes() {
        children.push(AttrNode {
            tag: XML_NODE_TAG,
            keyword: format!("@{}", attr.name()),
            value: NodeValue::Xml {
                value: attr.value().to_owned(),
                is_attribute: true,
            },
            children: Vec::new(),
            expanded: false,
        });
    }

    let mut text_parts: Vec<String> = Vec::new();
    for child in node.children() {
        if child.is_element() {
            children.push(node_from_xml(child));
        } else if child.is_text()
            && let Some(t) = child.text()
        {
            let t = t.trim();
            if !t.is_empty() {
                text_parts.push(t.to_owned());
            }
        }
    }

    AttrNode {
        tag: XML_NODE_TAG,
        // Wrap element names in angle brackets so XML tags read as `<name>`,
        // distinct from XML attributes (which are `@`-prefixed) and DICOM tags.
        keyword: format!("<{}>", node.tag_name().name()),
        value: NodeValue::Xml {
            value: text_parts.join(" "),
            is_attribute: false,
        },
        children,
        expanded: false,
    }
}

/// Cheap pre-check: does the blob plausibly begin an XML document? Avoids full
/// UTF-8 validation + parsing on large binary values that clearly are not XML.
fn looks_like_xml_start(bytes: &[u8]) -> bool {
    const BOMS: [&[u8]; 3] = [
        &[0xEF, 0xBB, 0xBF], // UTF-8
        &[0xFF, 0xFE],       // UTF-16 LE
        &[0xFE, 0xFF],       // UTF-16 BE
    ];
    if BOMS.iter().any(|bom| bytes.starts_with(bom)) {
        return true;
    }
    // First non-whitespace byte is '<' (covers UTF-8 and UTF-16 LE without BOM).
    bytes
        .iter()
        .find(|&&b| !b.is_ascii_whitespace())
        .is_some_and(|&b| b == b'<')
}

/// Decode a byte blob to a `String`, honouring a leading UTF-8/UTF-16 BOM and
/// otherwise assuming UTF-8. Returns `None` when the bytes are not valid text.
fn decode_text(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]) {
        return std::str::from_utf8(rest).ok().map(str::to_owned);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE][..]) {
        return decode_utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF][..]) {
        return decode_utf16(rest, u16::from_be_bytes);
    }
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

fn decode_utf16(bytes: &[u8], to_u16: fn([u8; 2]) -> u16) -> Option<String> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| to_u16([c[0], c[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf<'a>(nodes: &'a [AttrNode], keyword: &str) -> Option<&'a AttrNode> {
        nodes.iter().find(|n| n.keyword == keyword)
    }

    #[test]
    fn parses_simple_document_into_root_and_children() {
        let xml = r#"<Report><Title>Hello</Title><Body>World</Body></Report>"#;
        let nodes = xml_nodes_from_str(xml).expect("valid xml");
        assert_eq!(nodes.len(), 1);
        let root = &nodes[0];
        assert_eq!(root.keyword, "<Report>");
        assert_eq!(root.children.len(), 2);

        let title = leaf(&root.children, "<Title>").unwrap();
        match &title.value {
            NodeValue::Xml {
                value,
                is_attribute,
            } => {
                assert_eq!(value, "Hello");
                assert!(!is_attribute);
            }
            _ => panic!("expected Xml node"),
        }
    }

    #[test]
    fn xml_attributes_become_prefixed_children() {
        let xml = r#"<Beam id="3" name="AP"><Name>Anterior</Name></Beam>"#;
        let nodes = xml_nodes_from_str(xml).unwrap();
        let root = &nodes[0];
        assert_eq!(root.keyword, "<Beam>");
        // Two attribute children (@id, @name) + one element child (Name).
        assert_eq!(root.children.len(), 3);
        let id = leaf(&root.children, "@id").unwrap();
        match &id.value {
            NodeValue::Xml {
                value,
                is_attribute,
            } => {
                assert_eq!(value, "3");
                assert!(is_attribute);
            }
            _ => panic!("expected Xml attribute node"),
        }
    }

    #[test]
    fn rejects_non_xml_text() {
        assert!(xml_nodes_from_str("just some text").is_none());
        assert!(xml_nodes_from_str("").is_none());
        assert!(xml_nodes_from_str("<not closed").is_none());
        assert!(xml_nodes_from_str("a < b and c > d").is_none());
    }

    #[test]
    fn handles_xml_declaration_and_leading_whitespace() {
        let xml = "  \n<?xml version=\"1.0\"?>\n<Root><A>1</A></Root>";
        let nodes = xml_nodes_from_str(xml).unwrap();
        assert_eq!(nodes[0].keyword, "<Root>");
    }

    #[test]
    fn decode_text_handles_utf8_bom() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"<R/>");
        assert_eq!(decode_text(&bytes).as_deref(), Some("<R/>"));
    }

    #[test]
    fn decode_text_handles_utf16le_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        for u in "<R/>".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(decode_text(&bytes).as_deref(), Some("<R/>"));
    }

    #[test]
    fn looks_like_xml_start_rejects_binary() {
        assert!(!looks_like_xml_start(&[0x00, 0x01, 0x02, 0x3C]));
        assert!(looks_like_xml_start(b"   <Root/>"));
        assert!(looks_like_xml_start(&[0xEF, 0xBB, 0xBF, b'<']));
    }
}
