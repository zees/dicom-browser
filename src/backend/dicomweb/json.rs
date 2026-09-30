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
/// See [`multipart_parts`]; the boundary is taken from the response's first
/// line. Returns a range into `bytes` so the caller can slice without copying,
/// or `None` if the response does not parse (use the raw bytes instead).
pub(super) fn first_multipart_body(bytes: &[u8]) -> Option<std::ops::Range<usize>> {
    multipart_parts(bytes, None)?
        .into_iter()
        .next()
        .map(|p| p.body)
}

/// For the start of a multipart/related body (its first delimiter line, the
/// part's headers and maybe some of its body): where the first part's body
/// starts, and the `Content-Length` its headers declare. `None` until the
/// blank line ending the headers is in `bytes`.
///
/// This is what reading a part as a stream needs — [`multipart_parts`] wants
/// the whole response.
pub(super) fn first_part_start(bytes: &[u8]) -> Option<(usize, Option<usize>)> {
    if !bytes.starts_with(b"--") {
        return None;
    }
    let line_end = find(bytes, b"\r\n")?;
    // A part without headers: the delimiter line is followed by the blank line.
    if bytes[line_end..].starts_with(b"\r\n\r\n") {
        return Some((line_end + 4, None));
    }
    let headers_end = line_end + 2 + find(&bytes[line_end + 2..], b"\r\n\r\n")?;
    Some((
        headers_end + 4,
        content_length(&bytes[line_end + 2..headers_end]),
    ))
}

/// One part of a multipart/related body, as ranges into the response buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PartRange {
    /// The part's header block (without the delimiter line).
    pub headers: std::ops::Range<usize>,
    pub body: std::ops::Range<usize>,
}

impl PartRange {
    /// The value of header `name` in this part, if present.
    pub fn header<'a>(&self, bytes: &'a [u8], name: &str) -> Option<&'a str> {
        header_value(&bytes[self.headers.clone()], name)
    }
}

/// Split a multipart/related body into its parts.
///
/// The boundary comes from `content_type`'s `boundary=` parameter when given,
/// else from the first line of the body (e.g. `--DICOMwebBrokerBoundary`).
/// When a part declares a `Content-Length` and the next delimiter sits exactly
/// there, that locates the body at once; otherwise the delimiter is searched
/// for. Before, the body end was always found by comparing the delimiter at
/// every byte of the body, which cost over half a second for a 100 MB RT Dose.
/// A final part whose closing delimiter is missing runs to the end of the body.
///
/// `None` if the body does not parse as multipart.
pub(super) fn multipart_parts(bytes: &[u8], content_type: Option<&str>) -> Option<Vec<PartRange>> {
    let delimiter: Vec<u8> = match content_type.and_then(|ct| media_type_param(ct, "boundary")) {
        Some(b) => format!("--{b}").into_bytes(),
        None => {
            let first_crlf = find(bytes, b"\r\n")?;
            bytes[..first_crlf].to_vec()
        }
    };
    if !delimiter.starts_with(b"--") || delimiter.len() < 3 {
        return None;
    }
    // Skip any preamble: the first delimiter is at the very start or after a CRLF.
    let mut pos = if bytes.starts_with(&delimiter) {
        0
    } else {
        find(bytes, &[b"\r\n", &delimiter[..]].concat())? + 2
    };
    let next_delimiter = [b"\r\n", &delimiter[..]].concat();
    let mut parts = Vec::new();
    loop {
        let after = pos + delimiter.len();
        let rest = bytes.get(after..)?;
        if rest.starts_with(b"--") || rest.is_empty() {
            break;
        }
        // The part headers run from the CRLF ending the delimiter line to the
        // blank line. Searching from that CRLF itself keeps a part without
        // headers ("--b\r\n\r\nbody") parseable.
        let line_end = after + find(rest, b"\r\n")?;
        let headers_len = find(&bytes[line_end..], b"\r\n\r\n")?;
        let headers = line_end..line_end + headers_len;
        let body_start = line_end + headers_len + 4;

        let body_end = content_length(&bytes[headers.clone()])
            .and_then(|len| body_start.checked_add(len))
            // Trust the header only where the delimiter confirms it.
            .filter(|&end| {
                bytes
                    .get(end..)
                    .is_some_and(|tail| tail.starts_with(&next_delimiter))
            })
            .or_else(|| {
                let body = bytes.get(body_start..)?;
                Some(body_start + find(body, &next_delimiter).unwrap_or(body.len()))
            })?;
        parts.push(PartRange {
            headers,
            body: body_start..body_end,
        });
        if body_end + next_delimiter.len() > bytes.len() {
            break;
        }
        pos = body_end + 2;
    }
    (!parts.is_empty()).then_some(parts)
}

/// A parameter of a media type such as
/// `multipart/related; type="application/dicom"; boundary=abc`, unquoted.
pub(super) fn media_type_param<'a>(media_type: &'a str, name: &str) -> Option<&'a str> {
    media_type.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case(name)
            .then(|| v.trim().trim_matches('"'))
    })
}

/// The bare media type (`image/jls` of `image/jls; transfer-syntax=…`), lowercased.
pub(super) fn bare_media_type(media_type: &str) -> String {
    media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn header_value<'a>(headers: &'a [u8], name: &str) -> Option<&'a str> {
    headers.split(|&b| b == b'\n').find_map(|line| {
        let line = std::str::from_utf8(line).ok()?;
        let (n, value) = line.split_once(':')?;
        n.trim().eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// The `Content-Length` of a multipart part's header block, if it has one.
fn content_length(headers: &[u8]) -> Option<usize> {
    header_value(headers, "content-length")?.parse().ok()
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

    fn bodies<'a>(response: &'a [u8], content_type: Option<&str>) -> Vec<&'a [u8]> {
        multipart_parts(response, content_type)
            .unwrap()
            .into_iter()
            .map(|p| &response[p.body])
            .collect()
    }

    #[test]
    fn several_parts_split_with_and_without_content_length() {
        let response = b"--B\r\nContent-Type: a\r\nContent-Length: 3\r\n\r\none\r\n\
--B\r\nContent-Type: b\r\n\r\ntwo\r\n--B\r\n\r\nthree\r\n--B--\r\n";
        assert_eq!(bodies(response, None), vec![&b"one"[..], b"two", b"three"]);
        let parts = multipart_parts(response, None).unwrap();
        assert_eq!(parts[1].header(response, "content-type"), Some("b"));
        assert_eq!(parts[2].header(response, "Content-Type"), None);
    }

    /// The header's boundary wins, and a preamble before the first delimiter
    /// is skipped.
    #[test]
    fn the_boundary_comes_from_the_content_type_header() {
        let response = b"preamble\r\n--xyz\r\n\r\nbody\r\n--xyz--";
        let ct = "multipart/related; type=\"application/octet-stream\"; boundary=\"xyz\"";
        assert_eq!(bodies(response, Some(ct)), vec![&b"body"[..]]);
        // Without the header the first line is taken as the delimiter, which
        // does not parse here.
        assert!(multipart_parts(response, None).is_none());
    }

    #[test]
    fn media_type_parameters_parse() {
        let ct = "multipart/related; type=\"image/jls\"; transfer-syntax=1.2.840.10008.1.2.4.80";
        assert_eq!(media_type_param(ct, "type"), Some("image/jls"));
        assert_eq!(
            media_type_param(ct, "Transfer-Syntax"),
            Some("1.2.840.10008.1.2.4.80")
        );
        assert_eq!(media_type_param(ct, "boundary"), None);
        assert_eq!(bare_media_type(" Image/JLS ; x=y"), "image/jls");
    }

    #[test]
    fn the_first_part_start_is_found_in_a_prefix() {
        let head = b"--B\r\nContent-Type: application/dicom\r\nContent-Length: 1578\r\n\r\nDICM";
        assert_eq!(first_part_start(head), Some((head.len() - 4, Some(1578))));
        // Headers not complete yet: ask for more.
        assert_eq!(first_part_start(&head[..30]), None);
        // No headers at all.
        assert_eq!(first_part_start(b"--B\r\n\r\nDICM"), Some((7, None)));
        // No length declared.
        let head = b"--B\r\nContent-Type: application/dicom\r\n\r\nDICM";
        assert_eq!(first_part_start(head), Some((head.len() - 4, None)));
        assert_eq!(first_part_start(b"DICM"), None);
    }

    #[test]
    fn find_locates_the_first_occurrence() {
        assert_eq!(find(b"a\r\nb\r\n", b"\r\n"), Some(1));
        assert_eq!(find(b"abc", b"abcd"), None);
        assert_eq!(find(b"abc", b""), None);
    }
}
