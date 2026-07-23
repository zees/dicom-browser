//! Human-readable names for the DICOM-defined terms used in the
//! Specific Character Set (0008,0005) attribute (PS3.3 Table C.12-2).

/// `(defined term, human-readable name)`. Includes both the single-byte-only
/// form (e.g. `"ISO_IR 100"`) and the code-extension form used when the
/// attribute is multi-valued (e.g. `"ISO 2022 IR 100"`), since both may
/// appear as a component value.
static CHARACTER_SET_NAMES: &[(&str, &str)] = &[
    ("ISO_IR 6", "ASCII"),
    ("ISO 2022 IR 6", "ASCII"),
    ("ISO_IR 100", "Latin-1, Western Europe"),
    ("ISO 2022 IR 100", "Latin-1, Western Europe"),
    ("ISO_IR 101", "Latin-2, Central Europe"),
    ("ISO 2022 IR 101", "Latin-2, Central Europe"),
    ("ISO_IR 109", "Latin-3, Southern Europe"),
    ("ISO 2022 IR 109", "Latin-3, Southern Europe"),
    ("ISO_IR 110", "Latin-4, Northern Europe"),
    ("ISO 2022 IR 110", "Latin-4, Northern Europe"),
    ("ISO_IR 144", "Cyrillic"),
    ("ISO 2022 IR 144", "Cyrillic"),
    ("ISO_IR 127", "Arabic"),
    ("ISO 2022 IR 127", "Arabic"),
    ("ISO_IR 126", "Greek"),
    ("ISO 2022 IR 126", "Greek"),
    ("ISO_IR 138", "Hebrew"),
    ("ISO 2022 IR 138", "Hebrew"),
    ("ISO_IR 148", "Latin-5, Turkish"),
    ("ISO 2022 IR 148", "Latin-5, Turkish"),
    ("ISO_IR 203", "Latin-9, Western Europe"),
    ("ISO 2022 IR 203", "Latin-9, Western Europe"),
    ("ISO_IR 13", "Japanese, Katakana"),
    ("ISO 2022 IR 13", "Japanese, Katakana"),
    ("ISO_IR 166", "Thai"),
    ("ISO 2022 IR 166", "Thai"),
    ("ISO_IR 192", "Unicode, UTF-8"),
    ("GB18030", "Chinese, GB18030"),
    ("GBK", "Chinese, GBK"),
    // Multi-byte, code-extension only — never appear without "ISO 2022 IR".
    ("ISO 2022 IR 87", "Japanese, Kanji"),
    ("ISO 2022 IR 159", "Japanese, Supplementary Kanji"),
    ("ISO 2022 IR 149", "Korean"),
    ("ISO 2022 IR 58", "Simplified Chinese, GB2312"),
];

/// Look up the human-readable name of a single Specific Character Set
/// defined term, e.g. `"ISO_IR 100"` -> `"Latin-1, Western Europe"`.
pub fn resolve_character_set_name(term: &str) -> Option<&'static str> {
    let term = term.trim();
    CHARACTER_SET_NAMES
        .iter()
        .find(|(code, _)| *code == term)
        .map(|(_, name)| *name)
}

/// Format the Specific Character Set (0008,0005) display value, appending the
/// resolved name of each component in brackets, e.g.
/// `"ISO_IR 192 (Unicode, UTF-8)"`. The attribute is multi-valued (VM 1-n);
/// components are backslash-separated and resolved independently. Components
/// with no match (including an empty first value, meaning the default
/// repertoire) are left unchanged.
pub fn format_specific_character_set(display: &str) -> String {
    display
        .split('\\')
        .map(|term| match resolve_character_set_name(term) {
            Some(name) => format!("{term} ({name})"),
            None => term.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_single_value() {
        assert_eq!(
            format_specific_character_set("ISO_IR 192"),
            "ISO_IR 192 (Unicode, UTF-8)"
        );
    }

    #[test]
    fn resolves_multi_value_with_code_extension() {
        assert_eq!(
            format_specific_character_set("ISO 2022 IR 100\\ISO 2022 IR 126"),
            "ISO 2022 IR 100 (Latin-1, Western Europe)\\ISO 2022 IR 126 (Greek)"
        );
    }

    #[test]
    fn leaves_unknown_and_empty_components_unchanged() {
        assert_eq!(format_specific_character_set(""), "");
        assert_eq!(
            format_specific_character_set("\\ISO 2022 IR 87"),
            "\\ISO 2022 IR 87 (Japanese, Kanji)"
        );
        assert_eq!(format_specific_character_set("BOGUS"), "BOGUS");
    }
}
