use crate::dicomhelper::dicom_file::{AttrNode, EmbeddedFormat, NodeValue};

use super::EMBEDDED_NODE_TAG;

// ---------------------------------------------------------------------------
// XML
// ---------------------------------------------------------------------------

/// Parse `text` as a whole XML document and convert it to attribute nodes.
/// Returns `None` if the text is not well-formed XML.
pub(super) fn xml_nodes_from_str(text: &str) -> Option<Vec<AttrNode>> {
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
            tag: EMBEDDED_NODE_TAG,
            keyword: format!("@{}", attr.name()),
            value: NodeValue::Embedded {
                format: EmbeddedFormat::Xml,
                value: attr.value().to_owned(),
            },
            children: Vec::new(),
            expanded: false,
            path: Default::default(),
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
        tag: EMBEDDED_NODE_TAG,
        // Wrap element names in angle brackets so XML tags read as `<name>`,
        // distinct from XML attributes (which are `@`-prefixed) and DICOM tags.
        keyword: format!("<{}>", node.tag_name().name()),
        value: NodeValue::Embedded {
            format: EmbeddedFormat::Xml,
            value: text_parts.join(" "),
        },
        children,
        expanded: false,
        path: Default::default(),
    }
}
