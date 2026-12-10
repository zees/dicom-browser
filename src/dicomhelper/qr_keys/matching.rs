//! How an SCP should read a matching key (PS3.4 C.2.2.2), and the syntax of
//! date/time values and ranges (PS3.5 6.2, PS3.4 C.2.2.2.5).

use super::LintKind;
use dicom_core::VR;
use dicom_core::value::Value;
use dicom_object::InMemDicomObject;
use dicom_object::mem::InMemElement;

/// The matching form of one key, as the editor shows it per row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    /// Zero-length value: the key is returned, nothing is filtered.
    Universal,
    /// `""`: matches entities whose value is empty (C.2.2.2.8).
    EmptyValue,
    /// One value, matched as is.
    Single,
    /// `*` or `?` in the value (C.2.2.2.4).
    Wildcard,
    /// `from-to`, `from-` or `-to` (C.2.2.2.5).
    Range,
    /// Several values separated by `\`; for a UI key, List of UID matching
    /// (C.2.2.2.2).
    List,
    /// A sequence of at most one item, matched item by item (C.2.2.2.6).
    Sequence,
}

impl MatchKind {
    pub fn label(self) -> &'static str {
        match self {
            MatchKind::Universal => "universal",
            MatchKind::EmptyValue => "empty value",
            MatchKind::Single => "single value",
            MatchKind::Wildcard => "wildcard",
            MatchKind::Range => "range",
            MatchKind::List => "list",
            MatchKind::Sequence => "sequence",
        }
    }
}

/// The matching form of `value` (all values joined with `\`) under `vr`.
///
/// Classifies the syntax, not its validity: `2024*` in a DA key is a
/// wildcard, which the linter then flags. A `-` is a range only where the VR
/// gives it that meaning (DA/TM/DT, and the numeric strings IS/DS where a
/// range is a likely mistake); in a name it is just a character.
pub fn match_kind(vr: VR, value: &str) -> MatchKind {
    if vr == VR::SQ {
        return MatchKind::Sequence;
    }
    let v = value.trim_matches([' ', '\0']);
    if v.is_empty() {
        return MatchKind::Universal;
    }
    if v == "\"\"" {
        return MatchKind::EmptyValue;
    }
    if v.contains('\\') {
        return MatchKind::List;
    }
    if v.contains(['*', '?']) {
        return MatchKind::Wildcard;
    }
    let is_range = match vr {
        VR::DA | VR::TM => v.contains('-'),
        VR::DT => split_dt_range(v).is_some(),
        VR::IS | VR::DS => numeric_range_dash(v),
        _ => false,
    };
    if is_range {
        MatchKind::Range
    } else {
        MatchKind::Single
    }
}

/// [`match_kind`] of an element, with its own (possibly overridden) VR.
pub fn element_match_kind(elem: &InMemElement) -> MatchKind {
    match elem.value() {
        Value::Sequence(_) => MatchKind::Sequence,
        Value::Primitive(pv) => match_kind(elem.vr(), &pv.to_str()),
        _ => MatchKind::Single,
    }
}

/// A `-` that is neither a sign (first character, or after an exponent).
fn numeric_range_dash(v: &str) -> bool {
    let b = v.as_bytes();
    (1..b.len()).any(|i| b[i] == b'-' && !matches!(b[i - 1], b'e' | b'E'))
}

/// A date, time or date-time value, normalized so that string order is
/// chronological order (a partial value is padded to its earliest instant).
type Instant = String;

/// Check a DA/TM/DT value: a single value or a range. `Err` names what is
/// wrong. Other VRs, universal and empty-value matching are `Ok`.
pub fn validate_temporal(vr: VR, value: &str) -> Result<(), String> {
    let parse: fn(&str) -> Result<Instant, String> = match vr {
        VR::DA => parse_da,
        VR::TM => parse_tm,
        VR::DT => parse_dt,
        _ => return Ok(()),
    };
    let v = value.trim_matches([' ', '\0']);
    if v.is_empty() || v == "\"\"" || v.contains('\\') || v.contains(['*', '?']) {
        // Universal / empty-value / list / wildcard: other lints' business.
        return Ok(());
    }
    let (from, to) = match vr {
        VR::DT => match split_dt_range(v) {
            Some(parts) => parts,
            None => return parse(v).map(drop),
        },
        _ => {
            let dashes = v.matches('-').count();
            if dashes == 0 {
                return parse(v).map(drop);
            }
            if dashes > 1 {
                return Err(format!("range `{v}` has {dashes} dashes"));
            }
            v.split_once('-').expect("one dash")
        }
    };
    if from.is_empty() && to.is_empty() {
        return Err("range `-` has neither end".to_owned());
    }
    let from_at = (!from.is_empty())
        .then(|| parse(from).map_err(|e| format!("range start: {e}")))
        .transpose()?;
    let to_at = (!to.is_empty())
        .then(|| parse(to).map_err(|e| format!("range end: {e}")))
        .transpose()?;
    // A TM range whose end is earlier than its start is not flagged: it
    // reads naturally as spanning midnight, and SCPs differ on it.
    if let (Some(f), Some(t)) = (from_at, to_at)
        && vr != VR::TM
        && f > t
    {
        return Err(format!("range start {from} is after its end {to}"));
    }
    Ok(())
}

/// The two ends of a DA/TM/DT range value (`from-to`, `from-`, `-to`; an
/// absent end is `""`), split where the matcher splits it. `None` when the
/// value is not one range (a single value, several dashes, another VR).
pub fn range_parts(vr: VR, value: &str) -> Option<(String, String)> {
    let v = value.trim_matches([' ', '\0']);
    let (from, to) = match vr {
        VR::DT => split_dt_range(v)?,
        VR::DA | VR::TM if v.matches('-').count() == 1 => v.split_once('-')?,
        _ => return None,
    };
    Some((from.to_owned(), to.to_owned()))
}

/// Whether a returned value satisfies the matching key the query sent
/// (PS3.4 C.2.2.2), judged locally to show where an SCP ignored a filter.
///
/// `query` and `returned` are whole values (several values joined with
/// `\`); a returned value matches when any of its values does. `None`: this
/// side cannot tell (a sequence, a range over numbers, a value that does not
/// parse). PN is compared case-insensitively: whether an SCP does is its own
/// choice, and flagging that would be noise.
pub fn value_matches(vr: VR, query: &str, returned: &str) -> Option<bool> {
    if vr == VR::SQ {
        return None;
    }
    let q = query.trim_matches([' ', '\0']);
    let returned = returned.trim_matches([' ', '\0']);
    let values: Vec<&str> = returned
        .split('\\')
        .map(|v| v.trim_matches([' ', '\0']))
        .collect();
    let fold = |s: &str| {
        if vr == VR::PN {
            s.to_lowercase()
        } else {
            s.to_owned()
        }
    };
    match match_kind(vr, q) {
        MatchKind::Universal => Some(true),
        MatchKind::EmptyValue => Some(returned.is_empty()),
        MatchKind::Sequence => None,
        MatchKind::Single => Some(values.iter().any(|v| fold(v) == fold(q))),
        MatchKind::List => {
            let wanted: Vec<String> = q.split('\\').map(|w| fold(w.trim())).collect();
            Some(values.iter().any(|v| wanted.contains(&fold(v))))
        }
        MatchKind::Wildcard => Some(values.iter().any(|v| glob(&fold(q), &fold(v)))),
        MatchKind::Range => {
            let parse: fn(&str) -> Result<Instant, String> = match vr {
                VR::DA => parse_da,
                VR::TM => parse_tm,
                VR::DT => parse_dt,
                _ => return None,
            };
            let (from, to) = range_parts(vr, q)?;
            let from = (!from.is_empty()).then(|| parse(&from)).transpose().ok()?;
            let to = (!to.is_empty()).then(|| parse(&to)).transpose().ok()?;
            let mut any = false;
            for v in values.iter().filter(|v| !v.is_empty()) {
                let at = parse(v).ok()?;
                let inside = match (&from, &to) {
                    // A TM range ending before it starts spans midnight.
                    (Some(f), Some(t)) if vr == VR::TM && f > t => at >= *f || at <= *t,
                    (f, t) => {
                        f.as_ref().is_none_or(|f| at >= *f) && t.as_ref().is_none_or(|t| at <= *t)
                    }
                };
                any |= inside;
            }
            Some(any)
        }
    }
}

/// `*` matches any run of characters, `?` exactly one.
fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Split a DT range at the `-` that leaves a valid date-time (or nothing) on
/// both sides. A DT may itself contain a `-` (a negative UTC offset), so a
/// value that parses whole as one date-time is not a range: `2024-0500` is
/// the year 2024 at UTC−05:00.
fn split_dt_range(v: &str) -> Option<(&str, &str)> {
    if parse_dt(v).is_ok() {
        return None;
    }
    v.match_indices('-').map(|(i, _)| i).find_map(|i| {
        let (from, to) = (&v[..i], &v[i + 1..]);
        let ok = |s: &str| s.is_empty() || parse_dt(s).is_ok();
        (!(from.is_empty() && to.is_empty()) && ok(from) && ok(to)).then_some((from, to))
    })
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn num(s: &str) -> u32 {
    s.parse().unwrap_or(0)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// DA: exactly `YYYYMMDD`, a real calendar date.
fn parse_da(s: &str) -> Result<Instant, String> {
    if s.len() != 8 || !digits(s) {
        return Err(format!("`{s}` is not a date (YYYYMMDD)"));
    }
    check_ymd(s, &s[..4], &s[4..6], &s[6..8])?;
    Ok(s.to_owned())
}

fn check_ymd(whole: &str, y: &str, m: &str, d: &str) -> Result<(), String> {
    let (y, m, d) = (num(y), num(m), num(d));
    if !(1..=12).contains(&m) {
        return Err(format!("`{whole}`: month {m:02} does not exist"));
    }
    if d < 1 || d > days_in_month(y, m) {
        return Err(format!(
            "`{whole}`: day {d:02} does not exist in {y:04}-{m:02}"
        ));
    }
    Ok(())
}

/// TM: `HH[MM[SS[.F{1,6}]]]`. Normalized to `HHMMSS.ffffff`.
fn parse_tm(s: &str) -> Result<Instant, String> {
    let bad = || format!("`{s}` is not a time (HH[MM[SS[.FFFFFF]]])");
    let (hms, frac) = match s.split_once('.') {
        Some((hms, frac)) => (hms, Some(frac)),
        None => (s, None),
    };
    if !digits(hms) || !matches!(hms.len(), 2 | 4 | 6) {
        return Err(bad());
    }
    if let Some(f) = frac
        && (hms.len() != 6 || !digits(f) || f.len() > 6)
    {
        return Err(bad());
    }
    let h = num(&hms[..2]);
    let m = hms.get(2..4).map_or(0, num);
    let sec = hms.get(4..6).map_or(0, num);
    // 60 is a leap second, which PS3.5 allows.
    if h > 23 || m > 59 || sec > 60 {
        return Err(format!(
            "`{s}`: {h:02}:{m:02}:{sec:02} is not a time of day"
        ));
    }
    Ok(format!("{hms:0<6}.{:0<6}", frac.unwrap_or("")))
}

/// DT: `YYYY[MM[DD[HH[MM[SS[.F{1,6}]]]]]][&ZZXX]`. Normalized to
/// `YYYYMMDDHHMMSS.ffffff`, the offset ignored for ordering.
fn parse_dt(s: &str) -> Result<Instant, String> {
    let bad = || format!("`{s}` is not a date-time (YYYY[MM[DD[HH[MM[SS[.F]]]]]][&ZZXX])");
    let (body, offset) = match s.rfind(['+', '-']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    if let Some(off) = offset {
        if off.len() != 4 || !digits(off) {
            return Err(bad());
        }
        if num(&off[..2]) > 14 || num(&off[2..]) > 59 {
            return Err(format!("`{s}`: UTC offset {off} is out of range"));
        }
    }
    let (main, frac) = match body.split_once('.') {
        Some((m, f)) => (m, Some(f)),
        None => (body, None),
    };
    if !digits(main) || !matches!(main.len(), 4 | 6 | 8 | 10 | 12 | 14) {
        return Err(bad());
    }
    if let Some(f) = frac
        && (main.len() != 14 || !digits(f) || f.len() > 6)
    {
        return Err(bad());
    }
    let y = &main[..4];
    let mo = main.get(4..6).unwrap_or("01");
    let d = main.get(6..8).unwrap_or("01");
    check_ymd(s, y, mo, d)?;
    if main.len() > 8 {
        let rest = &main[8..];
        let h = num(&rest[..2]);
        let mi = rest.get(2..4).map_or(0, num);
        let sec = rest.get(4..6).map_or(0, num);
        if h > 23 || mi > 59 || sec > 60 {
            return Err(format!(
                "`{s}`: {h:02}:{mi:02}:{sec:02} is not a time of day"
            ));
        }
    }
    Ok(format!("{main:0<14}.{:0<6}", frac.unwrap_or("")))
}

/// Problems with a non-temporal value's length or characters (PS3.5 6.2),
/// one message each. Wildcards are allowed characters here: whether the VR
/// allows wildcard matching is a separate lint.
pub(super) fn check_value(vr: VR, value: &str) -> Vec<(LintKind, String)> {
    let mut problems = Vec::new();
    let v = value.trim_matches([' ', '\0']);
    if v == "\"\"" {
        return problems;
    }
    for part in v.split('\\') {
        let part = part.trim_matches([' ', '\0']);
        if let Some(max) = max_len(vr) {
            let too_long = if vr == VR::PN {
                part.split('=').any(|g| g.chars().count() > max)
            } else {
                part.chars().count() > max
            };
            if too_long {
                problems.push((
                    LintKind::ValueTooLong,
                    format!(
                        "`{part}` is longer than {max} characters, the most a {vr} value may have"
                    ),
                ));
            }
        }
        if let Some(bad) = part.chars().find(|&c| !char_allowed(vr, c)) {
            problems.push((
                LintKind::BadCharacters,
                format!("`{bad}` is not allowed in a {vr} value (`{part}`)"),
            ));
        }
    }
    problems
}

/// Maximum value length in characters (PS3.5 Table 6.2-1; PN per component
/// group). DA/TM/DT are checked by their parsers.
fn max_len(vr: VR) -> Option<usize> {
    Some(match vr {
        VR::AE | VR::CS | VR::DS | VR::SH => 16,
        VR::AS => 4,
        VR::IS => 12,
        VR::LO | VR::PN | VR::UI => 64,
        VR::ST => 1024,
        VR::LT => 10240,
        _ => return None,
    })
}

fn char_allowed(vr: VR, c: char) -> bool {
    let wildcard = matches!(c, '*' | '?');
    match vr {
        VR::CS => {
            c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, ' ' | '_') || wildcard
        }
        VR::AS => c.is_ascii_digit() || matches!(c, 'D' | 'W' | 'M' | 'Y') || wildcard,
        VR::DS => c.is_ascii_digit() || matches!(c, '+' | '-' | 'E' | 'e' | '.' | ' '),
        VR::IS => c.is_ascii_digit() || matches!(c, '+' | '-' | ' '),
        VR::UI => c.is_ascii_digit() || c == '.' || wildcard,
        VR::AE => c != '\\' && !c.is_control(),
        // ESC introduces a character set switch (ISO 2022) in these VRs.
        VR::SH | VR::LO | VR::PN | VR::ST | VR::LT | VR::UC | VR::UT => {
            c == '\x1b'
                || !c.is_control()
                || (matches!(vr, VR::ST | VR::LT | VR::UT)
                    && matches!(c, '\r' | '\n' | '\t' | '\x0c'))
        }
        _ => true,
    }
}

/// Whether `vr` allows wildcard matching (PS3.4 C.2.2.2.4: not on dates,
/// times, UIDs, numbers or binary values).
pub(super) fn wildcard_allowed(vr: VR) -> bool {
    matches!(
        vr,
        VR::AE | VR::CS | VR::LO | VR::LT | VR::PN | VR::SH | VR::ST | VR::UC | VR::UR | VR::UT
    )
}

/// Whether the dataset's top level contains a non-ASCII character in any
/// text value.
pub(super) fn has_non_ascii(obj: &InMemDicomObject) -> bool {
    obj.iter().any(|e| match e.value() {
        Value::Primitive(pv) => {
            matches!(
                e.vr(),
                VR::SH | VR::LO | VR::PN | VR::ST | VR::LT | VR::UC | VR::UT
            ) && !pv.to_str().is_ascii()
        }
        _ => false,
    })
}
