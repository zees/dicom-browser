use dicom_core::{DataDictionary, Tag};
use serde_json::Value;
use crate::dicomhelper::private_attributes::lookup_private_name;
use crate::backend::DicomAttribute;

pub(super) fn get_tag_str(dataset: &Value, tag_hex: &str) -> String {
    dataset
        .as_object()
        .and_then(|obj| obj.get(tag_hex))
        .and_then(tag_value_to_string)
        .unwrap_or_default()
}

pub(super) fn tag_value_to_string(tag_obj: &Value) -> Option<String> {
    let values = tag_obj.get("Value")?.as_array()?;
    let first = values.first()?;

    if let Some(s) = first.as_str() {
        return Some(s.to_owned());
    }

    if let Some(obj) = first.as_object() {
        // Person Name values are represented as nested objects.
        for key in ["Alphabetic", "Ideographic", "Phonetic"] {
            if let Some(s) = obj.get(key).and_then(Value::as_str) {
                if !s.is_empty() {
                    return Some(s.to_owned());
                }
            }
        }
        return Some(first.to_string());
    }

    if first.is_number() || first.is_boolean() {
        return Some(first.to_string());
    }

    None
}

pub(super) fn collect_attributes(dataset: &Value) -> Vec<DicomAttribute> {
    let mut attrs = Vec::new();

    let Some(map) = dataset.as_object() else {
        return attrs;
    };

    let mut keys: Vec<&str> = map.keys().map(|k| k.as_str()).collect();
    keys.sort_unstable();

    for key in keys {
        if key.len() != 8 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }

        let group = u16::from_str_radix(&key[0..4], 16).ok();
        let element = u16::from_str_radix(&key[4..8], 16).ok();
        let (group, element) = match (group, element) {
            (Some(g), Some(e)) => (g, e),
            _ => continue,
        };

        let tag = Tag(group, element);
        let tag_str = format!("({group:04X},{element:04X})");
        let name = dicom_dictionary_std::StandardDataDictionary
            .by_tag(tag)
            .map(|entry| entry.alias.to_owned())
            .or_else(|| {
                // Private Creator element for this block lives at (group, 00bb).
                let creator_key = format!("{group:04X}{:04X}", element >> 8);
                lookup_private_name(tag, &get_tag_str(dataset, &creator_key))
            })
            .unwrap_or_else(|| tag_str.clone());

        let value = map
            .get(key)
            .and_then(tag_value_to_string)
            .unwrap_or_default();

        attrs.push(DicomAttribute::new(&tag_str, &name, &value));
    }

    attrs
}

/// Extract the body of the first part from a multipart/related response.
/// The boundary is read from the first line of the body (e.g. `--DICOMwebBrokerBoundary`).
/// Returns `None` if parsing fails (caller should fall back to raw bytes).
pub(super) fn extract_first_multipart_body(bytes: &[u8]) -> Option<Vec<u8>> {
    // First line is the boundary delimiter, e.g. "--DICOMwebBrokerBoundary\r\n"
    let first_crlf = bytes.windows(2).position(|w| w == b"\r\n")?;
    let delim_bytes = &bytes[..first_crlf]; // includes the leading "--"

    // Find the first boundary
    let start = bytes.windows(delim_bytes.len())
        .position(|w| w == delim_bytes)?;

    // Skip past it and the following \r\n
    let after_delim = start + delim_bytes.len();
    let rest = bytes.get(after_delim..)?;

    // Skip the part headers (ends with \r\n\r\n)
    let header_end = rest.windows(4).position(|w| w == b"\r\n\r\n")?;
    let body_start = after_delim + header_end + 4;

    // Find the next boundary to determine body end (\r\n + same delimiter)
    let body = bytes.get(body_start..)?;
    let next_delim: Vec<u8> = [b"\r\n", delim_bytes].concat();
    let body_len = body
        .windows(next_delim.len())
        .position(|w| w == next_delim.as_slice())
        .unwrap_or(body.len());

    Some(bytes[body_start..body_start + body_len].to_vec())
}
