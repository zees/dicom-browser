//! Detection and decoding of XML/JSON/YAML documents embedded in DICOM
//! attribute values.
//!
//! Some DICOM attributes carry a structured document as their value — either
//! directly in a text VR (e.g. `LT`, `ST`, `UT`, `UC`) or as raw bytes in a
//! binary VR (`OB`, `OW`, `UN`). When such a value is a complete, well-formed
//! document this module turns it into a tree of [`AttrNode`]s so the Attribute
//! Viewer can unfold it like a sequence — showing element names / object keys
//! and values in place of DICOM tags.
//!
//! Detection order is XML → JSON → YAML (strictest grammar first: JSON is a
//! subset of YAML, and almost any text parses as some YAML scalar). YAML is
//! only attempted for text VRs and only after a conservative line-structure
//! gate — false negatives are fine (the raw text is still shown), false
//! positives would mis-render ordinary free text.

use dicom_core::Tag;
use dicom_core::header::Header;
use dicom_object::mem::InMemElement;

use super::dicom_file::{AttrNode, EmbeddedFormat, NodeValue};

/// Placeholder tag for synthetic embedded-document nodes. They are identified
/// by their [`NodeValue::Embedded`] value, never by this tag, so the concrete
/// value does not matter — the UI blanks the Tag column for them.
const EMBEDDED_NODE_TAG: Tag = Tag(0x0000, 0x0000);

/// Upper bound on the payload we will try to interpret as a document. A
/// document carried in an attribute is small; the cap keeps us from
/// validating/parsing bulk binary values (overlays, LUTs, pixel data) that
/// cannot be relevant.
const MAX_EMBEDDED_BYTES: usize = 8 * 1024 * 1024;

/// The document tree decoded from an attribute value.
pub struct EmbeddedDecode {
    /// The detected document format.
    pub format: EmbeddedFormat,
    /// The decoded nodes. XML yields a single root-element node; JSON/YAML
    /// top-level entries become direct children of the attribute row.
    pub nodes: Vec<AttrNode>,
    /// The document text, used as the parent attribute's value preview.
    pub preview: String,
}

/// Try to decode an embedded XML/JSON/YAML document from a DICOM element.
///
/// `vr` is the element's VR string, `multiplicity` its value multiplicity and
/// `display` its text rendering (as produced by `PrimitiveValue::to_str`).
/// Returns the decoded tree when — and only when — the value is a complete,
/// well-formed document; returns `None` otherwise.
pub fn decode_embedded(
    elem: &InMemElement,
    vr: &str,
    multiplicity: u32,
    display: &str,
) -> Option<EmbeddedDecode> {
    // Text VRs: the rendered value already is the (candidate) document text.
    // YAML sniffing is restricted to the multi-line text VRs — any other
    // rendering (numbers, code strings) must not be misread as YAML.
    if display.len() <= MAX_EMBEDDED_BYTES
        && let Some((format, nodes)) =
            nodes_from_text(display, matches!(vr, "LT" | "ST" | "UT" | "UC"))
    {
        return Some(EmbeddedDecode {
            format,
            nodes,
            preview: display.to_owned(),
        });
    }

    // Binary VRs: interpret the raw bytes as text, then parse. Only XML and
    // JSON — there is no reliable byte-level pre-check for YAML.
    if matches!(vr, "OB" | "OW" | "UN") {
        // Never treat bulk pixel data as a document.
        if elem.tag() == Tag(0x7FE0, 0x0010) {
            return None;
        }
        // Estimate the byte length from the multiplicity and skip oversized
        // values before the (potentially allocating) `to_bytes` conversion.
        let bytes_per_elem = if vr == "OW" { 2 } else { 1 };
        if (multiplicity as usize).saturating_mul(bytes_per_elem) > MAX_EMBEDDED_BYTES {
            return None;
        }
        let bytes = elem.to_bytes().ok()?;
        if !looks_like_embedded_start(&bytes) {
            return None;
        }
        let text = decode_text(&bytes)?;
        let (format, nodes) = nodes_from_text(&text, false)?;
        return Some(EmbeddedDecode {
            format,
            nodes,
            preview: text,
        });
    }

    None
}

/// Run the format detectors over `text`, strictest first. Each has a cheap
/// pre-check before the real parse; the first successful parse wins.
fn nodes_from_text(text: &str, allow_yaml: bool) -> Option<(EmbeddedFormat, Vec<AttrNode>)> {
    let trimmed = text.trim();
    if trimmed.starts_with('<')
        && let Some(nodes) = xml_nodes_from_str(trimmed)
    {
        return Some((EmbeddedFormat::Xml, nodes));
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Some(nodes) = json_nodes_from_str(trimmed)
    {
        return Some((EmbeddedFormat::Json, nodes));
    }
    if allow_yaml
        && looks_like_yaml(trimmed)
        && let Some(nodes) = yaml_nodes_from_str(trimmed)
    {
        return Some((EmbeddedFormat::Yaml, nodes));
    }
    None
}

// ---------------------------------------------------------------------------
// XML
// ---------------------------------------------------------------------------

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
            tag: EMBEDDED_NODE_TAG,
            keyword: format!("@{}", attr.name()),
            value: NodeValue::Embedded {
                format: EmbeddedFormat::Xml,
                value: attr.value().to_owned(),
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
    }
}

// ---------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------

/// Parse `text` as a whole JSON document and convert it to attribute nodes.
/// The root must be an object or array with at least one entry — bare scalars
/// are valid JSON documents but must not unfold.
fn json_nodes_from_str(text: &str) -> Option<Vec<AttrNode>> {
    let root: serde_json::Value = serde_json::from_str(text).ok()?;
    let nodes = json_child_nodes(&root)?;
    if nodes.is_empty() { None } else { Some(nodes) }
}

/// Child rows of a JSON container (`None` for scalars): object entries keyed
/// by their key, array elements keyed `[i]`.
fn json_child_nodes(value: &serde_json::Value) -> Option<Vec<AttrNode>> {
    match value {
        serde_json::Value::Object(map) => Some(
            map.iter()
                .map(|(key, v)| node_from_json(key.clone(), v))
                .collect(),
        ),
        serde_json::Value::Array(items) => Some(
            items
                .iter()
                .enumerate()
                .map(|(i, v)| node_from_json(format!("[{i}]"), v))
                .collect(),
        ),
        _ => None,
    }
}

fn node_from_json(keyword: String, value: &serde_json::Value) -> AttrNode {
    AttrNode {
        tag: EMBEDDED_NODE_TAG,
        keyword,
        value: NodeValue::Embedded {
            format: EmbeddedFormat::Json,
            value: json_value_summary(value),
        },
        children: json_child_nodes(value).unwrap_or_default(),
        expanded: false,
    }
}

/// A scalar's string rendering, or a short `{n keys}` / `[n items]` summary
/// for containers.
fn json_value_summary(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".to_owned(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(items) => container_summary('[', items.len(), "item"),
        serde_json::Value::Object(map) => container_summary('{', map.len(), "key"),
    }
}

fn container_summary(open: char, n: usize, noun: &str) -> String {
    let close = if open == '[' { ']' } else { '}' };
    let plural = if n == 1 { "" } else { "s" };
    format!("{open}{n} {noun}{plural}{close}")
}

// ---------------------------------------------------------------------------
// YAML
// ---------------------------------------------------------------------------

/// Conservative pre-parse gate: nearly anything is valid YAML (`Manufacturer:
/// Varian` is a mapping, a plain sentence is a scalar), so only attempt the
/// parse when the text is multi-line (or starts with `---`) and at least two
/// lines look structural (`key:` or `- ` items).
fn looks_like_yaml(text: &str) -> bool {
    let trimmed = text.trim();
    if !(trimmed.lines().count() >= 2 || trimmed.starts_with("---")) {
        return false;
    }
    trimmed
        .lines()
        .filter(|l| is_structural_yaml_line(l))
        .count()
        >= 2
}

/// A line that looks like a YAML mapping entry (`key:` / `key: value`, key
/// without whitespace) or a sequence item (`- item`).
fn is_structural_yaml_line(line: &str) -> bool {
    let t = line.trim_start();
    if t == "-" || t.starts_with("- ") {
        return true;
    }
    if let Some(idx) = t.find(':') {
        let key = &t[..idx];
        let rest = &t[idx + 1..];
        return !key.is_empty()
            && !key.contains(char::is_whitespace)
            && !key.starts_with('#')
            && (rest.is_empty() || rest.starts_with(' '));
    }
    false
}

/// Parse `text` as a single YAML document and convert it to attribute nodes.
/// The root must be a mapping or sequence that is either non-trivial (≥ 2
/// entries) or contains a nested container; multi-document streams fail the
/// parse and stay plain text.
fn yaml_nodes_from_str(text: &str) -> Option<Vec<AttrNode>> {
    let root: serde_yaml_ng::Value = serde_yaml_ng::from_str(text).ok()?;
    if !yaml_root_acceptable(&root) {
        return None;
    }
    yaml_child_nodes(&root)
}

fn yaml_root_acceptable(root: &serde_yaml_ng::Value) -> bool {
    match root {
        serde_yaml_ng::Value::Mapping(map) => {
            map.len() >= 2 || map.iter().any(|(_, v)| yaml_is_container(v))
        }
        serde_yaml_ng::Value::Sequence(items) => {
            items.len() >= 2 || items.iter().any(yaml_is_container)
        }
        _ => false,
    }
}

fn yaml_is_container(value: &serde_yaml_ng::Value) -> bool {
    match value {
        serde_yaml_ng::Value::Mapping(_) | serde_yaml_ng::Value::Sequence(_) => true,
        serde_yaml_ng::Value::Tagged(tagged) => yaml_is_container(&tagged.value),
        _ => false,
    }
}

/// Child rows of a YAML container (`None` for scalars): mapping entries keyed
/// by their key's scalar rendering, sequence elements keyed `[i]`.
fn yaml_child_nodes(value: &serde_yaml_ng::Value) -> Option<Vec<AttrNode>> {
    match value {
        serde_yaml_ng::Value::Mapping(map) => Some(
            map.iter()
                .map(|(key, v)| node_from_yaml(yaml_value_summary(key), v))
                .collect(),
        ),
        serde_yaml_ng::Value::Sequence(items) => Some(
            items
                .iter()
                .enumerate()
                .map(|(i, v)| node_from_yaml(format!("[{i}]"), v))
                .collect(),
        ),
        serde_yaml_ng::Value::Tagged(tagged) => yaml_child_nodes(&tagged.value),
        _ => None,
    }
}

fn node_from_yaml(keyword: String, value: &serde_yaml_ng::Value) -> AttrNode {
    AttrNode {
        tag: EMBEDDED_NODE_TAG,
        keyword,
        value: NodeValue::Embedded {
            format: EmbeddedFormat::Yaml,
            value: yaml_value_summary(value),
        },
        children: yaml_child_nodes(value).unwrap_or_default(),
        expanded: false,
    }
}

/// A scalar's string rendering (non-string mapping keys included), or a short
/// `{n keys}` / `[n items]` summary for containers.
fn yaml_value_summary(value: &serde_yaml_ng::Value) -> String {
    match value {
        serde_yaml_ng::Value::Null => "null".to_owned(),
        serde_yaml_ng::Value::Bool(b) => b.to_string(),
        serde_yaml_ng::Value::Number(n) => n.to_string(),
        serde_yaml_ng::Value::String(s) => s.clone(),
        serde_yaml_ng::Value::Sequence(items) => container_summary('[', items.len(), "item"),
        serde_yaml_ng::Value::Mapping(map) => container_summary('{', map.len(), "key"),
        serde_yaml_ng::Value::Tagged(tagged) => yaml_value_summary(&tagged.value),
    }
}

// ---------------------------------------------------------------------------
// Byte-blob helpers (binary VR path)
// ---------------------------------------------------------------------------

/// Cheap pre-check: does the blob plausibly begin an XML or JSON document?
/// Avoids full UTF-8 validation + parsing on large binary values that clearly
/// are neither.
fn looks_like_embedded_start(bytes: &[u8]) -> bool {
    const BOMS: [&[u8]; 3] = [
        &[0xEF, 0xBB, 0xBF], // UTF-8
        &[0xFF, 0xFE],       // UTF-16 LE
        &[0xFE, 0xFF],       // UTF-16 BE
    ];
    if BOMS.iter().any(|bom| bytes.starts_with(bom)) {
        return true;
    }
    // First non-whitespace byte opens an XML tag or a JSON container (covers
    // UTF-8 and UTF-16 LE without BOM).
    bytes
        .iter()
        .find(|&&b| !b.is_ascii_whitespace())
        .is_some_and(|&b| matches!(b, b'<' | b'{' | b'['))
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

    fn embedded_value(node: &AttrNode) -> &str {
        match &node.value {
            NodeValue::Embedded { value, .. } => value,
            other => panic!("expected Embedded node, got {other:?}"),
        }
    }

    // -- XML --------------------------------------------------------------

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
            NodeValue::Embedded { format, value } => {
                assert_eq!(*format, EmbeddedFormat::Xml);
                assert_eq!(value, "Hello");
            }
            _ => panic!("expected Embedded node"),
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
        assert_eq!(embedded_value(id), "3");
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
    fn looks_like_embedded_start_rejects_binary() {
        assert!(!looks_like_embedded_start(&[0x00, 0x01, 0x02, 0x3C]));
        assert!(looks_like_embedded_start(b"   <Root/>"));
        assert!(looks_like_embedded_start(b" {\"a\": 1}"));
        assert!(looks_like_embedded_start(b"[1, 2]"));
        assert!(looks_like_embedded_start(&[0xEF, 0xBB, 0xBF, b'<']));
    }

    // -- JSON -------------------------------------------------------------

    #[test]
    fn json_object_with_nested_array_unfolds() {
        let json = r#"{"name": "AP", "mu": 120.5, "jaws": [1, 2], "meta": {"ok": true}}"#;
        let (format, nodes) = nodes_from_text(json, false).expect("valid json");
        assert_eq!(format, EmbeddedFormat::Json);
        // Top-level entries are direct children — no synthetic root node.
        assert_eq!(nodes.len(), 4);

        assert_eq!(embedded_value(leaf(&nodes, "name").unwrap()), "AP");
        assert_eq!(embedded_value(leaf(&nodes, "mu").unwrap()), "120.5");

        let jaws = leaf(&nodes, "jaws").unwrap();
        assert_eq!(embedded_value(jaws), "[2 items]");
        assert_eq!(jaws.children.len(), 2);
        assert_eq!(jaws.children[0].keyword, "[0]");
        assert_eq!(embedded_value(&jaws.children[0]), "1");

        let meta = leaf(&nodes, "meta").unwrap();
        assert_eq!(embedded_value(meta), "{1 key}");
        assert_eq!(embedded_value(leaf(&meta.children, "ok").unwrap()), "true");
    }

    #[test]
    fn json_array_root_unfolds() {
        let (format, nodes) = nodes_from_text(r#"["a", "b"]"#, false).unwrap();
        assert_eq!(format, EmbeddedFormat::Json);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].keyword, "[0]");
        assert_eq!(embedded_value(&nodes[1]), "b");
    }

    #[test]
    fn json_preserves_key_order() {
        let json = r#"{"zebra": 1, "alpha": 2, "mid": 3}"#;
        let (_, nodes) = nodes_from_text(json, false).unwrap();
        let keys: Vec<&str> = nodes.iter().map(|n| n.keyword.as_str()).collect();
        assert_eq!(keys, ["zebra", "alpha", "mid"]);
    }

    #[test]
    fn json_rejects_scalars_empties_and_garbage() {
        assert!(json_nodes_from_str("123").is_none());
        assert!(json_nodes_from_str("\"text\"").is_none());
        assert!(json_nodes_from_str("true").is_none());
        assert!(json_nodes_from_str("{}").is_none());
        assert!(json_nodes_from_str("[]").is_none());
        assert!(json_nodes_from_str("{\"a\": 1} trailing").is_none());
        assert!(nodes_from_text("{not json}", false).is_none());
    }

    #[test]
    fn ob_bytes_json_value_is_decoded() {
        use dicom_core::value::PrimitiveValue;
        use dicom_core::{DataElement, VR};

        let payload = b"{\"a\": 1, \"b\": 2}".to_vec();
        let multiplicity = payload.len() as u32;
        let elem: InMemElement = DataElement::new(
            Tag(0x0071, 0x1010),
            VR::OB,
            PrimitiveValue::U8(payload.into()),
        );
        let dec =
            decode_embedded(&elem, "OB", multiplicity, "").expect("json in OB bytes");
        assert_eq!(dec.format, EmbeddedFormat::Json);
        assert_eq!(dec.nodes.len(), 2);
        assert!(dec.preview.starts_with('{'));
    }

    // -- YAML -------------------------------------------------------------

    #[test]
    fn yaml_multiline_mapping_unfolds() {
        let yaml = "name: AP\nmu: 120.5\njaws:\n  - 1\n  - 2\n";
        let (format, nodes) = nodes_from_text(yaml, true).expect("valid yaml");
        assert_eq!(format, EmbeddedFormat::Yaml);
        assert_eq!(nodes.len(), 3);
        assert_eq!(embedded_value(leaf(&nodes, "name").unwrap()), "AP");

        let jaws = leaf(&nodes, "jaws").unwrap();
        assert_eq!(embedded_value(jaws), "[2 items]");
        assert_eq!(jaws.children[1].keyword, "[1]");
        assert_eq!(embedded_value(&jaws.children[1]), "2");
    }

    #[test]
    fn yaml_list_unfolds() {
        let yaml = "- first\n- second\n- third\n";
        let (format, nodes) = nodes_from_text(yaml, true).unwrap();
        assert_eq!(format, EmbeddedFormat::Yaml);
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0].keyword, "[0]");
        assert_eq!(embedded_value(&nodes[2]), "third");
    }

    #[test]
    fn yaml_nested_containers_get_summaries() {
        let yaml = "beam:\n  name: AP\n  mu: 120\nisocenter:\n  - 0.0\n  - 1.5\n  - -3.0\n";
        let (_, nodes) = nodes_from_text(yaml, true).unwrap();
        assert_eq!(embedded_value(leaf(&nodes, "beam").unwrap()), "{2 keys}");
        assert_eq!(
            embedded_value(leaf(&nodes, "isocenter").unwrap()),
            "[3 items]"
        );
    }

    #[test]
    fn yaml_rejects_free_text_and_trivia() {
        // Single-line mapping: valid YAML, but must stay plain text.
        assert!(nodes_from_text("Manufacturer: Varian", true).is_none());
        // Plain sentences.
        assert!(nodes_from_text("just some text", true).is_none());
        assert!(
            nodes_from_text("First line of a comment.\nSecond line of a comment.", true).is_none()
        );
        // Multi-line but only one structural line.
        assert!(nodes_from_text("Status: approved\nby Dr. X", true).is_none());
        // Single-entry scalar mapping (trivia) even when multi-line.
        assert!(nodes_from_text("key: value\n# just a comment", true).is_none());
        // Not attempted at all when YAML sniffing is disabled (non-text VRs).
        assert!(nodes_from_text("name: AP\nmu: 120\n", false).is_none());
    }

    #[test]
    fn yaml_single_entry_with_nested_container_unfolds() {
        let yaml = "beam:\n  name: AP\n  mu: 120\n";
        let (format, nodes) = nodes_from_text(yaml, true).unwrap();
        assert_eq!(format, EmbeddedFormat::Yaml);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].children.len(), 2);
    }

    // -- Precedence ---------------------------------------------------------

    #[test]
    fn json_document_wins_over_yaml() {
        // Valid JSON is also valid YAML; the stricter format must win.
        let json = "{\"a\": 1,\n \"b\": 2}";
        let (format, _) = nodes_from_text(json, true).unwrap();
        assert_eq!(format, EmbeddedFormat::Json);
    }
}
