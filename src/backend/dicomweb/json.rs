use crate::backend::DicomAttribute;
use crate::dicomhelper::private_attributes::lookup_private_name;
use dicom_core::{DataDictionary, Tag};
use serde_json::Value;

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
            if let Some(s) = obj.get(key).and_then(Value::as_str)
                && !s.is_empty()
            {
                return Some(s.to_owned());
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

/// Where the body of the first part of a multipart/related response lies.
///
/// The boundary is read from the first line of the response (e.g.
/// `--DICOMwebBrokerBoundary`). When the part declares a `Content-Length` and
/// the next delimiter sits exactly there, that locates the body at once;
/// otherwise the delimiter is searched for. Before, the body end was always
/// found by comparing the delimiter at every byte of the body, which cost over
/// half a second for a 100 MB RT Dose.
///
/// Returns a range into `bytes` so the caller can slice without copying, or
/// `None` if the response does not parse (use the raw bytes instead).
pub(super) fn first_multipart_body(bytes: &[u8]) -> Option<std::ops::Range<usize>> {
    // First line is the boundary delimiter, e.g. "--DICOMwebBrokerBoundary\r\n".
    let first_crlf = find(bytes, b"\r\n")?;
    let delimiter = &bytes[..first_crlf];

    // The part headers run from that CRLF to the blank line. Searching from the
    // CRLF itself keeps a part without headers ("--b\r\n\r\nbody") parseable.
    let headers_len = find(&bytes[first_crlf..], b"\r\n\r\n")?;
    let headers = &bytes[first_crlf..first_crlf + headers_len];
    let body_start = first_crlf + headers_len + 4;

    let next_delimiter = [b"\r\n", delimiter].concat();
    if let Some(len) = content_length(headers) {
        let end = body_start.checked_add(len)?;
        // Trust the header only where the delimiter confirms it.
        if bytes
            .get(end..)
            .is_some_and(|tail| tail.starts_with(&next_delimiter))
        {
            return Some(body_start..end);
        }
    }
    let body = bytes.get(body_start..)?;
    let body_len = find(body, &next_delimiter).unwrap_or(body.len());
    Some(body_start..body_start + body_len)
}

/// The `Content-Length` of a multipart part's header block, if it has one.
fn content_length(headers: &[u8]) -> Option<usize> {
    headers.split(|&b| b == b'\n').find_map(|line| {
        let line = std::str::from_utf8(line).ok()?;
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse().ok())
            .flatten()
    })
}

/// Position of `needle` in `haystack`. Checks the first byte before comparing
/// the rest, so searching a binary DICOM body does not run a full comparison at
/// every position.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    let last_start = haystack.len().checked_sub(needle.len())?;
    (0..=last_start).find(|&i| haystack[i] == first && haystack[i + 1..i + needle.len()] == *rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(headers: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!("--B\r\n{headers}\r\n").into_bytes();
        out.extend_from_slice(body);
        out.extend_from_slice(b"\r\n--B--\r\n");
        out
    }

    fn body_of(response: &[u8]) -> Option<&[u8]> {
        first_multipart_body(response).map(|r| &response[r])
    }

    /// With a Content-Length the body is located directly — even one that
    /// happens to contain the delimiter, which a search would cut short.
    #[test]
    fn content_length_locates_the_body() {
        let body = b"DICM\r\n--B\r\nstill the body";
        let response = part(
            &format!(
                "Content-Type: application/dicom\r\nContent-Length: {}\r\n",
                body.len()
            ),
            body,
        );
        assert_eq!(body_of(&response), Some(&body[..]));
    }

    #[test]
    fn without_content_length_the_delimiter_is_searched() {
        let response = part("Content-Type: application/dicom\r\n", b"DICM payload");
        assert_eq!(body_of(&response), Some(&b"DICM payload"[..]));
    }

    /// A Content-Length the delimiter does not confirm is ignored, never used to
    /// truncate or overrun the instance.
    #[test]
    fn an_unconfirmed_content_length_falls_back_to_the_search() {
        for declared in [3, 500] {
            let response = part(&format!("content-length: {declared}\r\n"), b"DICM payload");
            assert_eq!(
                body_of(&response),
                Some(&b"DICM payload"[..]),
                "declared {declared}"
            );
        }
    }

    #[test]
    fn a_part_without_headers_parses() {
        let response = part("", b"DICM");
        assert_eq!(body_of(&response), Some(&b"DICM"[..]));
    }

    #[test]
    fn a_response_that_is_not_multipart_yields_none() {
        assert_eq!(first_multipart_body(b"--no line break at all"), None);
    }

    #[test]
    fn find_locates_the_first_occurrence() {
        assert_eq!(find(b"a\r\nb\r\n", b"\r\n"), Some(1));
        assert_eq!(find(b"abc", b"abcd"), None);
        assert_eq!(find(b"abc", b""), None);
    }
}
