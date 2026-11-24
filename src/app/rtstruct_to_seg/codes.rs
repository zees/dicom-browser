//! Segment codes of converted ROIs (plan-75 §2.6), first match wins:
//!
//! 1. the user's mapping file, by ROI name (case-insensitive);
//! 2. the phantom's TG-263 table, by ROI name (`phantom_export::codes`);
//! 3. the RT ROI Interpreted Type: `EXTERNAL` → Entire body, `GTV`/`CTV`/
//!    `PTV` → the target volume (CID 9534) under "RT Target";
//! 4. "Tissue" / "Tissue" (SCT 85756007, CID 7150 / CID 7165), reported.
//!
//! The plan named "Spatial and Relational Concept" / "Region of interest" as
//! the fallback; CID 7165 has no "Region of interest" concept, so the
//! fallback is the generic Tissue pair the phantom and common SEG tools use.
//!
//! Mapping file (TOML), each code `[value, scheme, meaning]`:
//!
//! ```toml
//! [roi."Parotid_L"]
//! category = ["123037004", "SCT", "Anatomical Structure"]
//! type = ["45289007", "SCT", "Parotid gland"]
//! modifier = ["7771000", "SCT", "Left"]   # optional
//! ```

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use dicom_core::Tag;
use phantom::StructureInfo;
use serde::{Deserialize, Serialize};

use crate::app::phantom_export::codes::{Codes, segment as phantom_segment};
use crate::app::phantom_export::{code, put_seq};

const TAG_SEGMENTED_PROPERTY_TYPE_MODIFIER_CODE_SEQ: Tag = Tag(0x0062, 0x0011);

/// Where an ROI's codes came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CodeSource {
    Mapping,
    Tg263,
    InterpretedType,
    Fallback,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MappingEntry {
    category: [String; 3],
    #[serde(rename = "type")]
    kind: [String; 3],
    modifier: Option<[String; 3]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MappingFile {
    #[serde(default)]
    roi: HashMap<String, MappingEntry>,
}

/// A user mapping, ROI name (lower case) → codes.
#[derive(Default)]
pub(crate) struct CodeMap {
    entries: HashMap<String, MappingEntry>,
}

impl CodeMap {
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: MappingFile = toml::from_str(text).map_err(|e| e.to_string())?;
        for (name, e) in &file.roi {
            let all = [Some(&e.category), Some(&e.kind), e.modifier.as_ref()];
            if all
                .into_iter()
                .flatten()
                .flatten()
                .any(|v| v.trim().is_empty())
            {
                return Err(format!("roi \"{name}\": a code has an empty part"));
            }
        }
        Ok(Self {
            entries: file
                .roi
                .into_iter()
                .map(|(k, v)| (k.trim().to_lowercase(), v))
                .collect(),
        })
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn get(&self, name: &str) -> Option<Codes> {
        let e = self.entries.get(&name.trim().to_lowercase())?;
        let c = |v: &[String; 3]| code(&v[0], &v[1], &v[2]);
        let mut kind = c(&e.kind);
        if let Some(m) = &e.modifier {
            put_seq(
                &mut kind,
                TAG_SEGMENTED_PROPERTY_TYPE_MODIFIER_CODE_SEQ,
                vec![c(m)],
            );
        }
        Some(Codes {
            category: c(&e.category),
            kind,
            role: None,
        })
    }
}

/// The phantom's anatomy with TG-263 names, by lower-case name.
fn tg263() -> &'static HashMap<String, StructureInfo> {
    static TABLE: OnceLock<HashMap<String, StructureInfo>> = OnceLock::new();
    TABLE.get_or_init(|| {
        crate::model::phantom::PhantomRecipe::from_seed(1)
            .build()
            .structures()
            .iter()
            .filter(|s| s.roi && s.tg263 && !s.target)
            .map(|s| (s.name.to_lowercase(), s.clone()))
            .collect()
    })
}

/// The codes of ROI `name` with interpreted type `interpreted`.
pub(crate) fn codes_for(
    name: &str,
    interpreted: &str,
    map: Option<&CodeMap>,
) -> (Codes, CodeSource) {
    if let Some(c) = map.and_then(|m| m.get(name)) {
        return (c, CodeSource::Mapping);
    }
    if let Some(info) = tg263().get(&name.trim().to_lowercase()) {
        return (phantom_segment(info, false), CodeSource::Tg263);
    }
    let target = |value: &str, meaning: &str| Codes {
        category: code("130041", "DCM", "RT Target"),
        kind: code(value, "SCT", meaning),
        role: None,
    };
    match interpreted.trim().to_uppercase().as_str() {
        "EXTERNAL" => (
            Codes {
                category: code("123037004", "SCT", "Anatomical Structure"),
                kind: code("38266002", "SCT", "Entire body"),
                role: None,
            },
            CodeSource::InterpretedType,
        ),
        "GTV" => (target("228791009", "GTV"), CodeSource::InterpretedType),
        "CTV" => (target("228792002", "CTV"), CodeSource::InterpretedType),
        "PTV" => (target("228793007", "PTV"), CodeSource::InterpretedType),
        _ => (
            Codes {
                category: code("85756007", "SCT", "Tissue"),
                kind: code("85756007", "SCT", "Tissue"),
                role: None,
            },
            CodeSource::Fallback,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_object::InMemDicomObject;

    fn value(item: &InMemDicomObject) -> String {
        item.element(Tag(0x0008, 0x0100))
            .unwrap()
            .to_str()
            .unwrap()
            .trim()
            .to_owned()
    }

    #[test]
    fn precedence_mapping_tg263_type_fallback() {
        let map = CodeMap::parse(
            r#"
            [roi."brainstem"]
            category = ["1", "X", "Cat"]
            type = ["2", "X", "Type"]
            modifier = ["3", "X", "Mod"]
            "#,
        )
        .unwrap();
        let (c, s) = codes_for("BrainStem", "ORGAN", Some(&map));
        assert_eq!((value(&c.kind), s), ("2".to_owned(), CodeSource::Mapping));
        assert!(
            c.kind
                .element(TAG_SEGMENTED_PROPERTY_TYPE_MODIFIER_CODE_SEQ)
                .is_ok()
        );

        let (c, s) = codes_for("Brainstem", "ORGAN", None);
        assert_eq!(
            (value(&c.kind), s),
            ("15926001".to_owned(), CodeSource::Tg263)
        );

        let (c, s) = codes_for("PTV_70", "PTV", Some(&map));
        assert_eq!(
            (value(&c.kind), value(&c.category), s),
            (
                "228793007".to_owned(),
                "130041".to_owned(),
                CodeSource::InterpretedType
            )
        );
        let (c, s) = codes_for("Body", "EXTERNAL", None);
        assert_eq!(
            (value(&c.kind), s),
            ("38266002".to_owned(), CodeSource::InterpretedType)
        );

        let (c, s) = codes_for("Couch", "SUPPORT", None);
        assert_eq!(
            (value(&c.kind), s),
            ("85756007".to_owned(), CodeSource::Fallback)
        );
    }

    #[test]
    fn a_bad_mapping_file_is_an_error() {
        assert!(
            CodeMap::parse("[roi.x]\ncategory = [\"1\", \"X\"]\ntype = [\"2\",\"X\",\"T\"]")
                .is_err()
        );
        assert!(
            CodeMap::parse("[roi.x]\ncategory = [\"\", \"X\", \"C\"]\ntype = [\"2\",\"X\",\"T\"]")
                .is_err()
        );
        assert!(
            CodeMap::parse(
                "[roi.x]\ncategory = [\"1\", \"X\", \"C\"]\ntype = [\"2\",\"X\",\"T\"]\ncolour = 1"
            )
            .is_err()
        );
    }
}
