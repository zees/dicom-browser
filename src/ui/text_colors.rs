//! Process-global cache of resolved text colours, built from
//! [`crate::config::TextColors`]. Renderers `Arc::clone` [`resolved`] once per
//! panel; [`set`] is called at startup and again whenever the settings dialog
//! Applies changes, so edits take effect on the next frame without a restart.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, RwLock};

use egui::Color32;

use crate::config::TextColors as TextColorsConfig;

pub struct ResolvedTextColors {
    pub attribute_default: Option<Color32>,
    pub tree_default: Option<Color32>,
    /// Empty when `colorize_values == false`.
    by_vr: HashMap<[u8; 2], Color32>,
}

impl ResolvedTextColors {
    pub fn for_vr(&self, vr: &str) -> Option<Color32> {
        vr_key(vr).and_then(|key| self.by_vr.get(&key).copied())
    }
}

/// Normalize a VR token to a case-insensitive lookup key. Tokens that are not
/// two ASCII letters (junk, empty strings, `AT`/`SQ` are fine as keys but simply
/// never get inserted since they carry no colour rule) return `None`.
fn vr_key(vr: &str) -> Option<[u8; 2]> {
    let bytes = vr.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1].is_ascii_alphabetic() {
        Some([bytes[0].to_ascii_uppercase(), bytes[1].to_ascii_uppercase()])
    } else {
        None
    }
}

fn color32(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

fn build(cfg: &TextColorsConfig) -> ResolvedTextColors {
    let mut by_vr = HashMap::new();
    if cfg.colorize_values {
        for rule in &cfg.vr_rules {
            let color = color32(rule.color);
            for vr in &rule.vrs {
                if let Some(key) = vr_key(vr) {
                    // First match wins: an earlier rule's colour is never overwritten.
                    by_vr.entry(key).or_insert(color);
                }
            }
        }
    }
    ResolvedTextColors {
        attribute_default: cfg.attribute_default.map(color32),
        tree_default: cfg.tree_default.map(color32),
        by_vr,
    }
}

static RESOLVED: LazyLock<RwLock<Arc<ResolvedTextColors>>> = LazyLock::new(|| {
    RwLock::new(Arc::new(ResolvedTextColors {
        attribute_default: None,
        tree_default: None,
        by_vr: HashMap::new(),
    }))
});

pub fn resolved() -> Arc<ResolvedTextColors> {
    RESOLVED.read().unwrap().clone()
}

pub fn set(cfg: &TextColorsConfig) {
    *RESOLVED.write().unwrap() = Arc::new(build(cfg));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VrColorRule;

    fn cfg_with(colorize_values: bool) -> TextColorsConfig {
        TextColorsConfig {
            attribute_default: None,
            tree_default: None,
            colorize_values,
            vr_rules: crate::config::TextColors::default().vr_rules,
        }
    }

    #[test]
    fn default_rules_resolve_every_listed_vr() {
        let resolved = build(&cfg_with(true));
        let expect_color = |vrs: &[&str], color: [u8; 3]| {
            for vr in vrs {
                assert_eq!(
                    resolved.for_vr(vr),
                    Some(color32(color)),
                    "VR {vr} should resolve to {color:?}"
                );
            }
        };
        expect_color(
            &["AE", "AS", "CS", "LO", "LT", "SH", "ST", "UC", "UR", "UT"],
            [0xCE, 0x91, 0x78],
        );
        expect_color(
            &["DS", "IS", "FL", "FD", "SL", "SS", "SV", "UL", "US", "UV"],
            [0xB5, 0xCE, 0xA8],
        );
        expect_color(&["UI"], [0x4E, 0xC9, 0xB0]);
        expect_color(&["PN"], [0xDC, 0xDC, 0xAA]);
        expect_color(&["DA", "DT", "TM"], [0x56, 0x9C, 0xD6]);
        expect_color(
            &["OB", "OD", "OF", "OL", "OV", "OW", "UN"],
            [0x80, 0x80, 0x80],
        );
    }

    #[test]
    fn structural_vrs_keep_default_color() {
        let resolved = build(&cfg_with(true));
        assert_eq!(resolved.for_vr("AT"), None);
        assert_eq!(resolved.for_vr("SQ"), None);
    }

    #[test]
    fn lookup_is_case_insensitive() {
        let resolved = build(&cfg_with(true));
        assert_eq!(resolved.for_vr("pn"), resolved.for_vr("PN"));
        assert_eq!(resolved.for_vr("Ui"), resolved.for_vr("UI"));
    }

    #[test]
    fn colorize_values_false_disables_all_lookups() {
        let resolved = build(&cfg_with(false));
        assert_eq!(resolved.for_vr("PN"), None);
        assert_eq!(resolved.for_vr("DS"), None);
    }

    #[test]
    fn first_matching_rule_wins_on_duplicate_vr() {
        let mut cfg = cfg_with(true);
        cfg.vr_rules.insert(
            0,
            VrColorRule {
                description: "Decimals".to_owned(),
                vrs: vec!["DS".to_owned()],
                color: [1, 2, 3],
            },
        );
        let resolved = build(&cfg);
        assert_eq!(resolved.for_vr("DS"), Some(color32([1, 2, 3])));
    }

    #[test]
    fn junk_tokens_are_skipped_without_panicking() {
        let mut cfg = cfg_with(true);
        cfg.vr_rules.push(VrColorRule {
            description: "Junk".to_owned(),
            vrs: vec!["".to_owned(), "XYZ".to_owned(), "1".to_owned()],
            color: [9, 9, 9],
        });
        let resolved = build(&cfg);
        assert_eq!(resolved.for_vr(""), None);
        assert_eq!(resolved.for_vr("XYZ"), None);
    }
}
