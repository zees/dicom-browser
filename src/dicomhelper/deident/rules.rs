//! The custom rule language (plan-33 §6).
//!
//! One rule per line, `#` starts a comment. A rule either deletes an attribute
//! or assigns it a value, at a path that may descend through sequences:
//!
//! ```text
//! rule    := delete | assign
//! delete  := "-" path
//! assign  := path op value
//! op      := "=" | "?=" | "+="     # set | replace if present | add if absent
//! path    := ( seq "->" )* leaf
//! seq     := "(" hex4 "," hex4 ")" [ ":" index ]   # descended into
//! leaf    := "(" hex4 "," hex4 ")" [ "[" VR "]" ]  # acted on — never indexed
//! index   := digits | "*"
//! ```
//!
//! The optional `[VR]` on the leaf (plan-56) names the VR for an attribute the
//! dictionary does not know — a private tag — or overrides the one an existing
//! element has.
//!
//! # `:n` binds to its own step
//!
//! An index is the 1-based item number **of the step it is written on**, not of
//! the step that follows it. These two paths end at the same leaf but reach it
//! differently:
//!
//! ```text
//! (0008,1115)->(0008,1140):2->(0008,1155)   every item of 1115, item 2 of 1140
//! (0008,1115):2->(0008,1140)->(0008,1155)   item 2 of 1115, every item of 1140
//! ```
//!
//! An omitted index — or `:*` — means every item. An index on the final step is
//! a parse error rather than a reinterpretation: silently guessing what the
//! author meant is exactly the failure mode an anonymizer must not have.
//!
//! # Creation
//!
//! An assign creates a missing leaf in every item its path resolves to. A
//! missing *intermediate* sequence is created — with one item — only when its
//! step carries an explicit `:1`. With no index or `:*` there are no items to
//! walk, and with `:n` (n > 1) there is no defined way to materialize n items,
//! so both are a no-op that is reported rather than guessed at.
//!
//! Rules run after every profile action, so a rule always wins.

use dicom_core::{Tag, VR};

/// Which items of a sequence step a path walks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Index {
    /// No index, or `:*` — every item.
    All,
    /// `:n`, 1-based.
    Item(usize),
}

/// One sequence step of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathStep {
    pub tag: Tag,
    pub index: Index,
}

/// A path: zero or more sequence steps, then the attribute acted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulePath {
    pub steps: Vec<PathStep>,
    pub leaf: Tag,
    /// `[VR]` written on the leaf, if any.
    pub vr: Option<VR>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleAction {
    /// `-path` — remove the attribute (`X`).
    Delete,
    /// `path=value` — set the value, creating the attribute when missing; an
    /// empty value is a zero-length value (`Z`), which is distinct from
    /// deleting the attribute.
    Assign(String),
    /// `path?=value` — set the value only where the attribute already exists.
    Replace(String),
    /// `path+=value` — create the attribute only where it does not exist yet.
    AddIfAbsent(String),
}

impl RuleAction {
    /// The value an assigning action writes.
    pub fn value(&self) -> Option<&str> {
        match self {
            RuleAction::Delete => None,
            RuleAction::Assign(v) | RuleAction::Replace(v) | RuleAction::AddIfAbsent(v) => Some(v),
        }
    }
}

/// Where a rule came from: the change table or the rule text (plan-56). Only
/// affects how messages name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RuleOrigin {
    Table,
    #[default]
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// 1-based line number in the rule text, or row number in the change
    /// table, for error reporting.
    pub line: usize,
    pub origin: RuleOrigin,
    pub path: RulePath,
    pub action: RuleAction,
}

impl Rule {
    /// "rule on line 3" / "change 3", for notes.
    pub fn label(&self) -> String {
        match self.origin {
            RuleOrigin::Text => format!("rule on line {}", self.line),
            RuleOrigin::Table => format!("change {}", self.line),
        }
    }
}

/// A rule line that did not parse, with the line number the editor marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleError {
    pub line: usize,
    pub origin: RuleOrigin,
    pub message: String,
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.origin {
            RuleOrigin::Text => write!(f, "line {}: {}", self.line, self.message),
            RuleOrigin::Table => write!(f, "change {}: {}", self.line, self.message),
        }
    }
}

/// The macros a value may contain (plan-33 §6.2). Validated at parse time so
/// the editor can mark a typo immediately rather than at run time.
pub const MACROS: [&str; 5] = ["uid", "today", "patient_id", "patient_name", "keep"];

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parse a whole rule text — one rule per line, `#` comments, blank lines
/// ignored. Returns the rules that parsed and every error, so the editor can
/// show all problems at once.
pub fn parse_rules(text: &str) -> (Vec<Rule>, Vec<RuleError>) {
    let mut rules = Vec::new();
    let mut errors = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = idx + 1;
        match parse_line(line, raw) {
            Ok(Some(rule)) => rules.push(rule),
            Ok(None) => {}
            Err(e) => errors.push(e),
        }
    }
    (rules, errors)
}

/// Parse a list of rule lines (the shape `DeidConfig::rules` stores).
pub fn parse_all(lines: &[String]) -> (Vec<Rule>, Vec<RuleError>) {
    parse_rules(&lines.join("\n"))
}

/// Parse the change table's compiled lines (plan-56 §1.3): one line per row,
/// row `n` reported as *change n*. A row has no comment syntax, so `#` is part
/// of its value.
pub fn parse_table_lines(lines: &[String]) -> (Vec<Rule>, Vec<RuleError>) {
    let mut rules = Vec::new();
    let mut errors = Vec::new();
    for (idx, text) in lines.iter().enumerate() {
        // `changes::compile` marks a row that could not become a rule with a
        // leading `!` and the reason.
        if let Some(reason) = text.strip_prefix('!') {
            errors.push(RuleError {
                line: idx + 1,
                origin: RuleOrigin::Table,
                message: reason.to_owned(),
            });
            continue;
        }
        match parse_rule_text(idx + 1, RuleOrigin::Table, text.trim()) {
            Ok(Some(rule)) => rules.push(rule),
            Ok(None) => {}
            Err(e) => errors.push(e),
        }
    }
    (rules, errors)
}

/// `Ok(None)` for a blank or comment line.
fn parse_line(line: usize, raw: &str) -> Result<Option<Rule>, RuleError> {
    // A `#` anywhere starts a comment. Values that need a literal `#` are not
    // supported; that is a deliberate trade for a comment syntax that works.
    let text = raw.split('#').next().unwrap_or("").trim();
    parse_rule_text(line, RuleOrigin::Text, text)
}

fn parse_rule_text(line: usize, origin: RuleOrigin, text: &str) -> Result<Option<Rule>, RuleError> {
    let err = |message: String| RuleError {
        line,
        origin,
        message,
    };
    if text.is_empty() {
        return Ok(None);
    }

    let (action, path_text) = if let Some(rest) = text.strip_prefix('-') {
        if rest.contains('=') {
            return Err(err(
                "a delete rule takes no value; write `-path` or `path=value`".to_owned(),
            ));
        }
        (RuleAction::Delete, rest.trim())
    } else if let Some((path_text, value)) = text.split_once('=') {
        let value = value.trim();
        validate_macros(value).map_err(err)?;
        let path_text = path_text.trim_end();
        if let Some(path) = path_text.strip_suffix('?') {
            (RuleAction::Replace(value.to_owned()), path.trim())
        } else if let Some(path) = path_text.strip_suffix('+') {
            (RuleAction::AddIfAbsent(value.to_owned()), path.trim())
        } else {
            (RuleAction::Assign(value.to_owned()), path_text.trim())
        }
    } else {
        return Err(err(
            "a rule is either `-path` (delete) or `path=value`, `path?=value`, \
             `path+=value` (assign)"
                .to_owned(),
        ));
    };

    let path = parse_path(path_text).map_err(err)?;
    if path.vr.is_some() && action == RuleAction::Delete {
        return Err(err("a delete rule takes no VR".to_owned()));
    }
    Ok(Some(Rule {
        line,
        origin,
        path,
        action,
    }))
}

fn parse_path(text: &str) -> Result<RulePath, String> {
    if text.is_empty() {
        return Err("the rule has no attribute path".to_owned());
    }
    let parts: Vec<&str> = text.split("->").map(str::trim).collect();
    let (last, seq_parts) = parts.split_last().expect("split always yields one part");

    let mut steps = Vec::with_capacity(seq_parts.len());
    for part in seq_parts {
        let (tag, index) = parse_step(part)?;
        steps.push(PathStep {
            tag,
            index: index.unwrap_or(Index::All),
        });
    }

    // `(gggg,eeee)[VR]` — the VR, if written, closes the leaf.
    let (last, vr) = match last.trim().strip_suffix(']') {
        Some(head) => {
            let open = head
                .rfind('[')
                .ok_or_else(|| format!("{last:?} has a `]` without a `[`"))?;
            let name = head[open + 1..].trim();
            let vr: VR = name
                .to_ascii_uppercase()
                .parse()
                .map_err(|_| format!("{name:?} is not a VR (write e.g. `[LO]`)"))?;
            if vr == VR::SQ {
                return Err("`[SQ]` cannot be assigned a value; descend with `->`".to_owned());
            }
            (&head[..open], Some(vr))
        }
        None => (*last, None),
    };
    let (leaf, leaf_index) = parse_step(last)?;
    if leaf_index.is_some() {
        return Err(format!(
            "an index may only appear on a step that is descended into with `->`, \
             but {} is the attribute being acted on",
            tag_text(leaf)
        ));
    }
    Ok(RulePath { steps, leaf, vr })
}

/// `(gggg,eeee)` or `(gggg,eeee):n` / `:*`.
fn parse_step(text: &str) -> Result<(Tag, Option<Index>), String> {
    let text = text.trim();
    let close = text
        .find(')')
        .ok_or_else(|| format!("{text:?} is not a tag of the form (gggg,eeee)"))?;
    let (tag_part, rest) = text.split_at(close + 1);
    let tag = parse_tag(tag_part)?;

    let rest = rest.trim();
    if rest.is_empty() {
        return Ok((tag, None));
    }
    let Some(index_text) = rest.strip_prefix(':') else {
        return Err(format!(
            "unexpected {rest:?} after {}; an index is written `:n` or `:*`",
            tag_text(tag)
        ));
    };
    let index_text = index_text.trim();
    if index_text == "*" {
        return Ok((tag, Some(Index::All)));
    }
    let n: usize = index_text.parse().map_err(|_| {
        format!("{index_text:?} is not an item index; write `:n` (1-based) or `:*`")
    })?;
    if n == 0 {
        return Err("item indices are 1-based, so `:0` names nothing".to_owned());
    }
    Ok((tag, Some(Index::Item(n))))
}

fn parse_tag(text: &str) -> Result<Tag, String> {
    let inner = text
        .trim()
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .ok_or_else(|| format!("{text:?} is not a tag of the form (gggg,eeee)"))?;
    let (group, element) = inner
        .split_once(',')
        .ok_or_else(|| format!("{text:?} is missing the comma in (gggg,eeee)"))?;
    let hex = |part: &str, what: &str| -> Result<u16, String> {
        let part = part.trim();
        if part.len() != 4 || !part.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!(
                "{part:?} is not a 4-digit hexadecimal {what} in {text:?}"
            ));
        }
        u16::from_str_radix(part, 16).map_err(|e| e.to_string())
    };
    Ok(Tag(hex(group, "group")?, hex(element, "element")?))
}

fn tag_text(tag: Tag) -> String {
    format!("({:04X},{:04X})", tag.group(), tag.element())
}

/// Reject `${...}` macros this engine does not know, at parse time.
fn validate_macros(value: &str) -> Result<(), String> {
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            return Err("unterminated `${` in the value".to_owned());
        };
        let name = &after[..end];
        if !MACROS.contains(&name) {
            return Err(format!(
                "unknown macro `${{{name}}}`; known macros are {}",
                MACROS
                    .iter()
                    .map(|m| format!("${{{m}}}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        rest = &after[end + 1..];
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Value macros
// ---------------------------------------------------------------------------

/// What the macros expand to for one job.
pub struct MacroContext<'a> {
    /// `${today}` — the job start date, `YYYYMMDD`.
    pub today: &'a str,
    /// `${patient_name}` — the replacement identity.
    pub patient_name: &'a str,
    /// `${patient_id}`.
    pub patient_id: &'a str,
}

/// Expand the macros in `value`. `current` is the attribute's value before the
/// rule runs, which `${keep}` returns and `${uid}` is keyed by; `map_uid` is the
/// job's UID source.
pub fn expand(
    value: &str,
    current: &str,
    ctx: &MacroContext<'_>,
    map_uid: &dyn Fn(&str) -> String,
) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            // `validate_macros` rejects this at parse time; be literal rather
            // than lose the text if a rule ever reaches here unvalidated.
            out.push_str(&rest[start..]);
            return out;
        };
        match &after[..end] {
            "uid" => out.push_str(&map_uid(current.trim())),
            "today" => out.push_str(ctx.today),
            "patient_name" => out.push_str(ctx.patient_name),
            "patient_id" => out.push_str(ctx.patient_id),
            "keep" => out.push_str(current),
            other => {
                out.push_str("${");
                out.push_str(other);
                out.push('}');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_dictionary_std::tags;

    fn one(text: &str) -> Rule {
        let (rules, errors) = parse_rules(text);
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(rules.len(), 1, "expected exactly one rule");
        rules.into_iter().next().unwrap()
    }

    fn error(text: &str) -> RuleError {
        let (rules, errors) = parse_rules(text);
        assert!(rules.is_empty(), "expected no rule, got {rules:?}");
        assert_eq!(errors.len(), 1, "expected exactly one error");
        errors.into_iter().next().unwrap()
    }

    #[test]
    fn parses_a_bare_assign() {
        let rule = one("(0010,0010)=ANON");
        assert_eq!(rule.path.leaf, tags::PATIENT_NAME);
        assert!(rule.path.steps.is_empty());
        assert_eq!(rule.action, RuleAction::Assign("ANON".to_owned()));
        assert_eq!(rule.line, 1);
    }

    #[test]
    fn parses_a_delete() {
        let rule = one("-(0010,0010)");
        assert_eq!(rule.path.leaf, tags::PATIENT_NAME);
        assert_eq!(rule.action, RuleAction::Delete);
    }

    /// An empty value is a zero-length value, not a deletion.
    #[test]
    fn empty_value_is_distinct_from_delete() {
        assert_eq!(
            one("(0010,0010)=").action,
            RuleAction::Assign(String::new())
        );
        assert_eq!(one("-(0010,0010)").action, RuleAction::Delete);
    }

    /// The two example paths of §6 end at the same leaf but index different
    /// steps — this is the whole point of "`:n` binds to its own step".
    #[test]
    fn index_binds_to_its_own_step() {
        let a = one("(0008,1115)->(0008,1140):2->(0008,1155)=x");
        assert_eq!(
            a.path.steps,
            vec![
                PathStep {
                    tag: tags::REFERENCED_SERIES_SEQUENCE,
                    index: Index::All
                },
                PathStep {
                    tag: tags::REFERENCED_IMAGE_SEQUENCE,
                    index: Index::Item(2)
                },
            ]
        );
        assert_eq!(a.path.leaf, tags::REFERENCED_SOP_INSTANCE_UID);

        let b = one("(0008,1115):2->(0008,1140)->(0008,1155)=x");
        assert_eq!(
            b.path.steps,
            vec![
                PathStep {
                    tag: tags::REFERENCED_SERIES_SEQUENCE,
                    index: Index::Item(2)
                },
                PathStep {
                    tag: tags::REFERENCED_IMAGE_SEQUENCE,
                    index: Index::All
                },
            ]
        );
        assert_eq!(b.path.leaf, tags::REFERENCED_SOP_INSTANCE_UID);

        assert_ne!(a.path, b.path, "the two paths must not resolve alike");
    }

    #[test]
    fn star_and_omitted_index_mean_every_item() {
        let star = one("(0008,1115):*->(0008,1155)=x");
        let bare = one("(0008,1115)->(0008,1155)=x");
        assert_eq!(star.path, bare.path);
        assert_eq!(star.path.steps[0].index, Index::All);
    }

    /// An index on the leaf is rejected, never reinterpreted.
    #[test]
    fn index_on_the_leaf_is_rejected() {
        let e = error("(0008,1115)->(0008,1140):2=x");
        assert_eq!(e.line, 1);
        assert!(
            e.message
                .contains("only appear on a step that is descended into"),
            "unhelpful message: {}",
            e.message
        );
        // Also on a single-step path.
        assert!(error("(0010,0010):1=x").message.contains("descended into"));
        assert!(error("-(0010,0010):1").message.contains("descended into"));
    }

    #[test]
    fn comments_and_blank_lines_are_skipped() {
        let text = "\
# a leading comment

(0010,0010)=ANON   # trailing comment

-(0010,1040)
";
        let (rules, errors) = parse_rules(text);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].action, RuleAction::Assign("ANON".to_owned()));
        assert_eq!(rules[0].line, 3);
        assert_eq!(rules[1].action, RuleAction::Delete);
        assert_eq!(rules[1].line, 5);
    }

    #[test]
    fn whitespace_is_tolerated() {
        let rule = one("  (0008,1115) :2 -> (0008,1155)  =  hello  ");
        assert_eq!(rule.path.steps[0].index, Index::Item(2));
        assert_eq!(rule.action, RuleAction::Assign("hello".to_owned()));
    }

    #[test]
    fn malformed_rules_are_rejected_with_a_line_number() {
        for (text, expect) in [
            ("(0010,0010)", "either `-path`"),
            ("0010,0010=x", "not a tag"),
            ("(10,0010)=x", "4-digit hexadecimal"),
            ("(001G,0010)=x", "4-digit hexadecimal"),
            ("(0010 0010)=x", "missing the comma"),
            ("(0008,1115):0->(0010,0010)=x", "1-based"),
            ("(0008,1115):x->(0010,0010)=x", "not an item index"),
            ("(0008,1115)!2->(0010,0010)=x", "unexpected"),
            ("-(0010,0010)=x", "takes no value"),
            ("=x", "no attribute path"),
            ("(0010,0010)=${nope}", "unknown macro"),
            ("(0010,0010)=${uid", "unterminated"),
        ] {
            let e = error(text);
            assert!(
                e.message.contains(expect),
                "{text:?} gave {:?}, expected it to mention {expect:?}",
                e.message
            );
            assert_eq!(e.line, 1);
        }
    }

    /// Errors carry the line they came from, and one bad line does not stop the
    /// good ones from parsing.
    #[test]
    fn errors_report_their_own_line() {
        let (rules, errors) = parse_rules("(0010,0010)=A\nrubbish\n-(0010,1040)\n(0010,0020):1=B");
        assert_eq!(rules.len(), 2);
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].line, 2);
        assert_eq!(errors[1].line, 4);
    }

    #[test]
    fn every_macro_expands() {
        let ctx = MacroContext {
            today: "20260901",
            patient_name: "ANONYMOUS",
            patient_id: "ANON001",
        };
        let map = |u: &str| format!("2.25.{}", u.replace('.', ""));
        let go = |value: &str, current: &str| expand(value, current, &ctx, &map);

        assert_eq!(go("${today}", ""), "20260901");
        assert_eq!(go("${patient_name}", ""), "ANONYMOUS");
        assert_eq!(go("${patient_id}", ""), "ANON001");
        assert_eq!(go("${keep}", "ORIGINAL"), "ORIGINAL");
        assert_eq!(go("${uid}", "1.2.3"), "2.25.123");
        // Macros compose with literal text and with each other.
        assert_eq!(go("ID-${patient_id}-${today}", ""), "ID-ANON001-20260901");
        assert_eq!(go("no macros here", "x"), "no macros here");
        assert_eq!(go("", "x"), "");
    }

    #[test]
    fn multi_valued_assignment_keeps_its_separators() {
        let rule = one(r"(0008,0008)=DERIVED\SECONDARY");
        assert_eq!(
            rule.action,
            RuleAction::Assign(r"DERIVED\SECONDARY".to_owned())
        );
    }

    #[test]
    fn parse_all_matches_parse_rules() {
        let lines = vec!["(0010,0010)=A".to_owned(), "-(0010,1040)".to_owned()];
        let (rules, errors) = parse_all(&lines);
        assert!(errors.is_empty());
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[1].line, 2);
    }

    #[test]
    fn replace_and_add_operators() {
        assert_eq!(
            one("(0008,1030)?=x").action,
            RuleAction::Replace("x".to_owned())
        );
        assert_eq!(
            one("(0008,1030) += x").action,
            RuleAction::AddIfAbsent("x".to_owned())
        );
        // A value may itself contain `=`; only the first one is the operator.
        assert_eq!(
            one("(0008,1030)=a=b").action,
            RuleAction::Assign("a=b".to_owned())
        );
    }

    #[test]
    fn explicit_vr_on_the_leaf() {
        let rule = one("(3006,0020)->(0071,1001)[lo]=x");
        assert_eq!(rule.path.vr, Some(VR::LO));
        assert_eq!(rule.path.leaf, Tag(0x0071, 0x1001));
        assert_eq!(rule.path.steps.len(), 1);
        assert!(error("(0071,1001)[XX]=x").message.contains("is not a VR"));
        assert!(error("(0071,1001)[SQ]=x").message.contains("descend"));
        assert!(error("-(0071,1001)[LO]").message.contains("takes no VR"));
    }
}
