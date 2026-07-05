use std::collections::HashMap;
use std::sync::OnceLock;

use dicom_core::Tag;

const GENERAL_PRIVATE_ATTRS_FILE: &str = "private_attributes.csv";
const LOCAL_PRIVATE_ATTRS_FILE: &str = "private_attributes.local.csv";

#[derive(Debug, Clone)]
struct PrivateAttribute {
    name: String,
    keyword: String,
    vr: String,
    vm: String,
    retired: String,
    private_creator_code: String,
}

#[derive(Default)]
struct PrivateDictionary {
    /// Keyed by `(group, offset)` where `offset` is the low byte of the element.
    /// The block byte is a placeholder in the source data (it is assigned
    /// dynamically per dataset), so entries sharing a `(group, offset)` are
    /// disambiguated at lookup time by their Private Creator code.
    by_group_offset: HashMap<(u16, u16), Vec<PrivateAttribute>>,
}

impl PrivateDictionary {
    fn load() -> Self {
        let mut dict = Self::default();
        dict.load_file(GENERAL_PRIVATE_ATTRS_FILE);
        dict.load_file(LOCAL_PRIVATE_ATTRS_FILE);
        dict
    }

    fn load_file(&mut self, path: &str) {
        let Ok(content) = std::fs::read_to_string(path) else {
            return;
        };

        for (line_idx, raw) in content.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            // Skip header row.
            if line_idx == 0 && line.starts_with("Tag;") {
                continue;
            }

            if let Some((key, attr)) = parse_private_attr_row(line) {
                self.by_group_offset.entry(key).or_default().push(attr);
            }
        }
    }

    /// Resolve a private attribute by its real tag and the Private Creator code
    /// that owns its block. `creator` must be the value of the Private Creator
    /// Data Element `(group, 00bb)` for the block `bb` of `tag`.
    fn lookup(&self, tag: Tag, creator: &str) -> Option<&PrivateAttribute> {
        let offset = tag.1 & 0x00FF;
        let entries = self.by_group_offset.get(&(tag.0, offset))?;
        let creator = creator.trim();
        entries.iter().find(|a| a.private_creator_code == creator)
    }
}

fn parse_private_attr_row(line: &str) -> Option<((u16, u16), PrivateAttribute)> {
    let parts: Vec<&str> = line.split(';').collect();
    if parts.len() < 7 {
        return None;
    }

    let key = parse_group_offset(parts[0].trim())?;
    Some((
        key,
        PrivateAttribute {
            name: parts[1].trim().to_owned(),
            keyword: parts[2].trim().to_owned(),
            vr: parts[3].trim().to_owned(),
            vm: parts[4].trim().to_owned(),
            retired: parts[5].trim().to_owned(),
            private_creator_code: parts[6].trim().to_owned(),
        },
    ))
}

#[allow(dead_code)]
pub fn lookup_private_metadata(
    tag: Tag,
    creator: &str,
) -> Option<(String, String, String, String, String, String)> {
    dictionary().lookup(tag, creator).map(|a| {
        (
            a.name.clone(),
            a.keyword.clone(),
            a.vr.clone(),
            a.vm.clone(),
            a.retired.clone(),
            a.private_creator_code.clone(),
        )
    })
}

/// The tag of the Private Creator Data Element that declares the block owning
/// `tag`. For a private data element `(gggg,bbee)` the creator lives at
/// `(gggg,00bb)`. Read this element's value and pass it as `creator` to the
/// `lookup_private_*` functions.
pub fn private_creator_tag(tag: Tag) -> Tag {
    Tag(tag.0, tag.1 >> 8)
}

/// Parse the `(group, element)` cell of a dictionary row into `(group, offset)`.
///
/// The block/high byte of the element is always a placeholder for private
/// attributes (it is assigned dynamically per dataset), so it is discarded and
/// only the low-byte offset is retained. Matching is done on
/// `(group, offset, private creator)`. Accepted element notations:
///   * `ee`      – offset only
///   * `xxee`    – `xx`/`XX` block placeholder + offset
///   * `[NN]-ee` – `[NN]` block/Supplement placeholder + offset
///   * `eeee`    – full element; the high byte is discarded
fn parse_group_offset(input: &str) -> Option<(u16, u16)> {
    let s = input.trim().trim_start_matches('(').trim_end_matches(')');
    let (group_hex, elem_spec) = s.split_once(',')?;
    let group = u16::from_str_radix(group_hex.trim(), 16).ok()?;
    let offset = parse_offset(elem_spec.trim())?;
    Some((group, offset))
}

fn parse_offset(spec: &str) -> Option<u16> {
    // Block-placeholder shorthand: "[NN]-ee" (the block/Supplement part is
    // ignored — only the offset after '-' matters).
    if let Some((_block, offset)) = spec.split_once('-') {
        return u8::from_str_radix(offset.trim(), 16).ok().map(u16::from);
    }

    match spec.len() {
        // "xxee" block placeholder, or full "eeee" element (high byte dropped).
        4 => {
            let (hi, lo) = spec.split_at(2);
            if hi.eq_ignore_ascii_case("xx") {
                u8::from_str_radix(lo, 16).ok().map(u16::from)
            } else {
                u16::from_str_radix(spec, 16).ok().map(|v| v & 0x00FF)
            }
        }
        // "ee" offset only.
        2 => u8::from_str_radix(spec, 16).ok().map(u16::from),
        _ => None,
    }
}

fn dictionary() -> &'static PrivateDictionary {
    static DICT: OnceLock<PrivateDictionary> = OnceLock::new();
    DICT.get_or_init(PrivateDictionary::load)
}

pub fn lookup_private_name(tag: Tag, creator: &str) -> Option<String> {
    dictionary().lookup(tag, creator).map(|a| a.name.clone())
}

pub fn lookup_private_keyword(tag: Tag, creator: &str) -> Option<String> {
    dictionary().lookup(tag, creator).map(|a| {
        if a.keyword.is_empty() {
            a.name.clone()
        } else {
            a.keyword.clone()
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_notations_to_group_and_offset() {
        // offset-only, xx placeholder (both cases), [NN]- placeholder, full element.
        assert_eq!(parse_group_offset("(0009,01)"), Some((0x0009, 0x01)));
        assert_eq!(parse_group_offset("(0009,xx01)"), Some((0x0009, 0x01)));
        assert_eq!(parse_group_offset("(0009,XX01)"), Some((0x0009, 0x01)));
        assert_eq!(parse_group_offset("(0009,[01]-01)"), Some((0x0009, 0x01)));
        assert_eq!(parse_group_offset("(0009,[10]-01)"), Some((0x0009, 0x01)));
        // Full element: the block/high byte is discarded, only the offset remains.
        assert_eq!(parse_group_offset("(3147,1204)"), Some((0x3147, 0x04)));
    }

    #[test]
    fn tolerates_malformed_bracket_row() {
        // Real row from the dictionary with a typo: ']' written as ')'.
        assert_eq!(parse_group_offset("(0401,[01)-10)"), Some((0x0401, 0x10)));
    }

    #[test]
    fn rejects_unparseable_element() {
        assert_eq!(parse_group_offset("(0009,zz)"), None);
        assert_eq!(parse_group_offset("(0009,)"), None);
        assert_eq!(parse_group_offset("no-parens"), None);
    }

    #[test]
    fn private_creator_tag_points_at_block_declaration() {
        // Data element (0009,1001) is in block 0x10 → creator at (0009,0010).
        assert_eq!(
            private_creator_tag(Tag(0x0009, 0x1001)),
            Tag(0x0009, 0x0010)
        );
        assert_eq!(
            private_creator_tag(Tag(0x0009, 0x7942)),
            Tag(0x0009, 0x0079)
        );
    }

    #[test]
    fn lookup_disambiguates_by_private_creator() {
        let mut dict = PrivateDictionary::default();
        let attr = |name: &str, creator: &str| PrivateAttribute {
            name: name.to_owned(),
            keyword: String::new(),
            vr: "LO".to_owned(),
            vm: "1".to_owned(),
            retired: String::new(),
            private_creator_code: creator.to_owned(),
        };
        // Same (group, offset), two different private creators — the real-world
        // collision that a bare-tag lookup cannot resolve.
        dict.by_group_offset.insert(
            (0x0009, 0x01),
            vec![
                attr(
                    "Subscription Parameter Sequence",
                    "Brainlab-S1-SubscriptionParameters",
                ),
                attr(
                    "Video Clip URL Sequence",
                    "Brainlab-S25-VideoClipCollection",
                ),
            ],
        );

        // Any real block byte resolves to the same offset; the creator selects.
        let sub = dict.lookup(Tag(0x0009, 0x1001), "Brainlab-S1-SubscriptionParameters");
        assert_eq!(
            sub.map(|a| a.name.as_str()),
            Some("Subscription Parameter Sequence")
        );

        let vid = dict.lookup(Tag(0x0009, 0x7901), "Brainlab-S25-VideoClipCollection");
        assert_eq!(
            vid.map(|a| a.name.as_str()),
            Some("Video Clip URL Sequence")
        );

        // Unknown creator (or an absent creator element) → no match, no guess.
        assert!(
            dict.lookup(Tag(0x0009, 0x1001), "Some-Other-Creator")
                .is_none()
        );
        assert!(dict.lookup(Tag(0x0009, 0x1001), "").is_none());
    }
}
