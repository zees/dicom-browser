//! The change table (plan-56 §1.3): the rule language as rows.
//!
//! A row is what the tab's table edits — *where*, *attribute*, *VR*, *action*,
//! *value* — and compiles to exactly one rule line, so the engine has one
//! language to run and one set of semantics to test. The rows run before the
//! rule text, so the text can refine what the table did.

use serde::{Deserialize, Serialize};

/// What a row does to its attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ChangeAction {
    /// Create or overwrite (`=`).
    #[default]
    Set,
    /// Overwrite only where the attribute exists (`?=`).
    ReplaceIfPresent,
    /// Create only where it does not exist (`+=`).
    AddIfAbsent,
    /// Zero-length value (`=` with nothing after it).
    Empty,
    /// Remove the attribute (`-`).
    Delete,
}

impl ChangeAction {
    pub const ALL: [ChangeAction; 5] = [
        ChangeAction::Set,
        ChangeAction::ReplaceIfPresent,
        ChangeAction::AddIfAbsent,
        ChangeAction::Empty,
        ChangeAction::Delete,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ChangeAction::Set => "Set",
            ChangeAction::ReplaceIfPresent => "Replace if present",
            ChangeAction::AddIfAbsent => "Add if absent",
            ChangeAction::Empty => "Empty",
            ChangeAction::Delete => "Delete",
        }
    }

    /// Whether the row's value field means anything.
    pub fn takes_value(self) -> bool {
        matches!(
            self,
            ChangeAction::Set | ChangeAction::ReplaceIfPresent | ChangeAction::AddIfAbsent
        )
    }
}

/// One row of the change table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChangeRow {
    /// Sequence steps in rule syntax, e.g. `(3006,0020)->` or
    /// `(3006,0039):2->(3006,0040)`; empty for the root data set. A missing
    /// trailing `->` is added.
    pub path: String,
    /// `(gggg,eeee)`, `ggggeeee` or a dictionary keyword.
    pub tag: String,
    /// VR name, for attributes the dictionary does not know (private tags).
    /// Empty: the existing element's VR, else the dictionary's.
    pub vr: String,
    pub action: ChangeAction,
    pub value: String,
}

impl ChangeRow {
    /// The rule line this row stands for, or why it cannot be one.
    pub fn to_rule_line(&self) -> Result<String, String> {
        let tag_text = self.tag.trim();
        if tag_text.is_empty() {
            return Err("no attribute".to_owned());
        }
        let tag = crate::dicomhelper::dicom_edit::parse_tag(tag_text)?;
        let mut path = self.path.trim().to_owned();
        if !path.is_empty() && !path.ends_with("->") {
            path.push_str("->");
        }
        let vr = self.vr.trim();
        let leaf = format!(
            "{path}({:04X},{:04X}){}",
            tag.group(),
            tag.element(),
            if vr.is_empty() || self.action == ChangeAction::Delete {
                String::new()
            } else {
                format!("[{}]", vr.to_ascii_uppercase())
            }
        );
        let value = self.value.trim();
        Ok(match self.action {
            ChangeAction::Set => format!("{leaf}={value}"),
            ChangeAction::ReplaceIfPresent => format!("{leaf}?={value}"),
            ChangeAction::AddIfAbsent => format!("{leaf}+={value}"),
            ChangeAction::Empty => format!("{leaf}="),
            ChangeAction::Delete => format!("-{leaf}"),
        })
    }
}

/// Compile the table to rule lines, one per row, in row order. A row that
/// does not compile yields a line the parser rejects, so its error lands on
/// that row's number rather than shifting every later row.
pub fn compile(rows: &[ChangeRow]) -> Vec<String> {
    rows.iter()
        .map(|row| match row.to_rule_line() {
            Ok(line) => line,
            Err(e) => format!("!{e}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dicomhelper::deident::rules::{Index, RuleAction, RuleOrigin, parse_table_lines};
    use dicom_core::{Tag, VR};

    fn row(path: &str, tag: &str, vr: &str, action: ChangeAction, value: &str) -> ChangeRow {
        ChangeRow {
            path: path.to_owned(),
            tag: tag.to_owned(),
            vr: vr.to_owned(),
            action,
            value: value.to_owned(),
        }
    }

    #[test]
    fn rows_compile_to_the_rule_language() {
        let rows = vec![
            row("", "PatientName", "", ChangeAction::Set, "TEST^RENAMED"),
            row(
                "(3006,0020)",
                "(3006,0028)",
                "",
                ChangeAction::AddIfAbsent,
                "x",
            ),
            row("", "00081030", "", ChangeAction::ReplaceIfPresent, "Fixed"),
            row("", "(0071,1001)", "lo", ChangeAction::Set, "private"),
            row("", "InstitutionName", "", ChangeAction::Delete, "ignored"),
            row("", "StudyID", "", ChangeAction::Empty, "ignored"),
        ];
        assert_eq!(
            compile(&rows),
            vec![
                "(0010,0010)=TEST^RENAMED",
                "(3006,0020)->(3006,0028)+=x",
                "(0008,1030)?=Fixed",
                "(0071,1001)[LO]=private",
                "-(0008,0080)",
                "(0020,0010)=",
            ]
        );

        let (rules, errors) = parse_table_lines(&compile(&rows));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(rules.len(), 6);
        assert!(rules.iter().all(|r| r.origin == RuleOrigin::Table));
        assert_eq!(rules[1].path.steps[0].index, Index::All);
        assert_eq!(rules[1].action, RuleAction::AddIfAbsent("x".to_owned()));
        assert_eq!(rules[2].action, RuleAction::Replace("Fixed".to_owned()));
        assert_eq!(rules[3].path.vr, Some(VR::LO));
        assert_eq!(rules[3].path.leaf, Tag(0x0071, 0x1001));
        assert_eq!(rules[4].action, RuleAction::Delete);
        assert_eq!(rules[5].action, RuleAction::Assign(String::new()));
    }

    #[test]
    fn a_bad_row_reports_its_own_number() {
        let rows = vec![
            row("", "PatientName", "", ChangeAction::Set, "A"),
            row("", "NoSuchKeyword", "", ChangeAction::Set, "B"),
            row("", "PatientID", "", ChangeAction::Set, "C"),
        ];
        let (rules, errors) = parse_table_lines(&compile(&rows));
        assert_eq!(rules.len(), 2);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].line, 2);
        assert!(
            errors[0].to_string().starts_with("change 2:"),
            "{}",
            errors[0]
        );
    }

    #[test]
    fn a_value_may_contain_a_hash_in_a_table_row() {
        let rows = vec![row(
            "",
            "StudyDescription",
            "",
            ChangeAction::Set,
            "Case #4",
        )];
        let (rules, errors) = parse_table_lines(&compile(&rows));
        assert!(errors.is_empty());
        assert_eq!(rules[0].action, RuleAction::Assign("Case #4".to_owned()));
    }
}
