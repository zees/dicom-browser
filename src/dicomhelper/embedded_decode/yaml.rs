use crate::dicomhelper::dicom_file::{AttrNode, EmbeddedFormat, NodeValue};

use super::{EMBEDDED_NODE_TAG, container_summary};

// ---------------------------------------------------------------------------
// YAML
// ---------------------------------------------------------------------------

/// Conservative pre-parse gate: nearly anything is valid YAML (`Manufacturer:
/// Varian` is a mapping, a plain sentence is a scalar), so only attempt the
/// parse when the text is multi-line (or starts with `---`) and at least two
/// lines look structural (`key:` or `- ` items).
pub(super) fn looks_like_yaml(text: &str) -> bool {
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
pub(super) fn yaml_nodes_from_str(text: &str) -> Option<Vec<AttrNode>> {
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
        path: Default::default(),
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
