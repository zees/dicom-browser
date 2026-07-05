use dicom_core::{
    dictionary::{DataDictionary, VirtualVr},
    header::Tag,
};
use dicom_dictionary_std::StandardDataDictionary;
use rayon::prelude::*;
use std::{collections::HashMap, sync::OnceLock};

/// Maps canonical tag string `"(GGGG,EEEE)"` → `(keyword, vr)`.
#[derive(Debug)]
pub struct DicomAttributeLookup {
    pub entries: HashMap<String, (String, String)>,
}

fn tag_to_string(tag: Tag) -> String {
    format!("({:04X},{:04X})", tag.group(), tag.element())
}

fn virtual_vr_display(vr: VirtualVr) -> String {
    match vr {
        VirtualVr::Exact(vr) => format!("{vr}"),
        VirtualVr::Xs => "US or SS".to_string(),
        VirtualVr::Ox => "OB or OW".to_string(),
        VirtualVr::Px => "OB or OW".to_string(),
        VirtualVr::Lt => "US or OW".to_string(),
        _ => "?".to_string(),
    }
}

// Same group list as the C++ code — excluding DICONDE/DICOS
const GROUPS: &[u16] = &[
    0x0008, 0x0010, 0x0012, 0x0016, 0x0018, 0x0020, 0x0022, 0x0024, 0x0028, 0x0032, 0x0034, 0x0038,
    0x003A, 0x0040, 0x0042, 0x0044, 0x0046, 0x0048, 0x0050, 0x0052, 0x0054, 0x0060, 0x0062, 0x0064,
    0x0066, 0x0068, 0x006A, 0x0070, 0x0072, 0x0074, 0x0076, 0x0078, 0x0080, 0x0082, 0x0088, 0x0100,
    0x0400, 0x1000, 0x2000, 0x2010, 0x2020, 0x2030, 0x2040, 0x2050, 0x2100, 0x2110, 0x2120, 0x2130,
    0x2200, 0x3002, 0x3004, 0x3006, 0x3008, 0x300A, 0x300C, 0x300E, 0x3010, 0x4000, 0x4008, 0x4FFE,
    0x5200, 0x5400, 0x5600, 0x7FE0, 0xFFFA, 0xFFFC,
];

impl DicomAttributeLookup {
    pub fn build() -> Self {
        let dict = StandardDataDictionary;

        let pairs: Vec<(String, String, String)> = GROUPS
            .par_iter()
            .flat_map(|&group| {
                (0x0000_u16..=0xFFFE)
                    .filter_map(|el| {
                        let tag = Tag(group, el);
                        dict.by_tag(tag).map(|e| {
                            (
                                tag_to_string(tag),
                                e.alias.to_string(),
                                virtual_vr_display(e.vr),
                            )
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect();

        let mut entries = HashMap::with_capacity(pairs.len());
        for (tag_str, name, vr) in pairs {
            // First entry wins (standard takes precedence over repeating groups)
            entries.entry(tag_str).or_insert((name, vr));
        }

        Self { entries }
    }
}

static LOOKUP: OnceLock<DicomAttributeLookup> = OnceLock::new();

pub fn global_lookup() -> &'static DicomAttributeLookup {
    LOOKUP.get_or_init(DicomAttributeLookup::build)
}
