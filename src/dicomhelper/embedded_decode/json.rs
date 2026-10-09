use crate::dicomhelper::dicom_file::{AttrNode, EmbeddedFormat, NodeValue};

use super::{EMBEDDED_NODE_TAG, container_summary};

// ---------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------

/// Parse `text` as a whole JSON document and convert it to attribute nodes.
/// The root must be an object or array with at least one entry — bare scalars
/// are valid JSON documents but must not unfold.
pub(super) fn json_nodes_from_str(text: &str) -> Option<Vec<AttrNode>> {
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
        path: Default::default(),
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
