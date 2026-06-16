use std::collections::HashMap;
use std::sync::OnceLock;

use dicom_core::Tag;

const GENERAL_PRIVATE_ATTRS_FILE: &str = "private_attributes.csv";
const LOCAL_PRIVATE_ATTRS_FILE: &str = "private_attributes.local.csv";

#[derive(Debug, Clone)]
struct PrivateAttribute {
    tag: Tag,
    name: String,
    keyword: String,
    vr: String,
    vm: String,
    retired: String,
    private_creator_code: String,
}

#[derive(Default)]
struct PrivateDictionary {
    by_tag: HashMap<Tag, Vec<PrivateAttribute>>,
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

            if let Some(attr) = parse_private_attr_row(line) {
                self.by_tag.entry(attr.tag).or_default().push(attr);
            }
        }
    }

    fn by_tag(&self, tag: Tag) -> Option<&PrivateAttribute> {
        self.by_tag.get(&tag).and_then(|v| v.first())
    }
}

fn parse_private_attr_row(line: &str) -> Option<PrivateAttribute> {
    let parts: Vec<&str> = line.split(';').collect();
    if parts.len() < 7 {
        return None;
    }

    let tag = parse_tag(parts[0].trim())?;
    Some(PrivateAttribute {
        tag,
        name: parts[1].trim().to_owned(),
        keyword: parts[2].trim().to_owned(),
        vr: parts[3].trim().to_owned(),
        vm: parts[4].trim().to_owned(),
        retired: parts[5].trim().to_owned(),
        private_creator_code: parts[6].trim().to_owned(),
    })
}

#[allow(dead_code)]
pub fn lookup_private_metadata(
    tag: Tag,
) -> Option<(String, String, String, String, String, String)> {
    dictionary().by_tag(tag).map(|a| {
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

fn parse_tag(input: &str) -> Option<Tag> {
    let s = input.trim().trim_start_matches('(').trim_end_matches(')');
    let (group_hex, elem_spec) = s.split_once(',')?;
    let group = u16::from_str_radix(group_hex.trim(), 16).ok()?;
    let element = parse_element_spec(elem_spec.trim())?;
    Some(Tag(group, element))
}

fn parse_element_spec(spec: &str) -> Option<u16> {
    // Supports standard form: "eeee"
    if spec.len() == 4 && spec.chars().all(|c| c.is_ascii_hexdigit()) {
        return u16::from_str_radix(spec, 16).ok();
    }

    // Supports private shorthand form: "[xx]-yy" => element 0xXXYY
    if let Some((block, offset)) = spec.split_once('-') {
        let block = block.trim();
        let offset = offset.trim();
        if block.starts_with('[') && block.ends_with(']') {
            let block_hex = &block[1..block.len() - 1];
            if block_hex.len() == 2
                && offset.len() == 2
                && block_hex.chars().all(|c| c.is_ascii_hexdigit())
                && offset.chars().all(|c| c.is_ascii_hexdigit())
            {
                let hi = u16::from_str_radix(block_hex, 16).ok()?;
                let lo = u16::from_str_radix(offset, 16).ok()?;
                return Some((hi << 8) | lo);
            }
        }
    }

    None
}

fn dictionary() -> &'static PrivateDictionary {
    static DICT: OnceLock<PrivateDictionary> = OnceLock::new();
    DICT.get_or_init(PrivateDictionary::load)
}

pub fn lookup_private_name(tag: Tag) -> Option<String> {
    dictionary().by_tag(tag).map(|a| a.name.clone())
}

pub fn lookup_private_keyword(tag: Tag) -> Option<String> {
    dictionary().by_tag(tag).map(|a| {
        if a.keyword.is_empty() {
            a.name.clone()
        } else {
            a.keyword.clone()
        }
    })
}

