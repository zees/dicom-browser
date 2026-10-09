//! Editing a DICOM data set (plan-55): addressing elements at any depth,
//! undoable edit operations, typed value parsing and validation.
//!
//! UI-independent. The editor writes exactly what the user asked for and
//! nothing else (plan-55 "Premise"): no operation here touches another
//! attribute as a side effect, and conformance problems are *warnings*. The
//! only hard errors are values that cannot be encoded at all.

use dicom_core::dictionary::{DataDictionary, DataDictionaryEntry};
use dicom_core::header::Header;
use dicom_core::value::{DataSetSequence, PrimitiveValue, Value};
use dicom_core::{DataElement, Length, Tag, VR};
use dicom_dictionary_std::StandardDataDictionary;
use dicom_encoding::text::{SpecificCharacterSet, TextCodec};
use dicom_object::InMemDicomObject;
use dicom_object::mem::InMemElement;

const TAG_SPECIFIC_CHARACTER_SET: Tag = Tag(0x0008, 0x0005);

// ---------------------------------------------------------------------------
// Addressing
// ---------------------------------------------------------------------------

/// The chain of sequence items leading to a data set: `[]` is the root,
/// `[(seq, 2)]` the third item of `seq` at the root, and so on.
pub type ItemChain = Vec<(Tag, usize)>;

/// Where a tree row lives in the data set.
///
/// An element row has `leaf = Some(tag)` and `items` naming the data set that
/// holds it. A sequence *item* row has `leaf = None` and `items` ending in that
/// item. Used as identity for the editor's expansion and selection, so it is
/// `Hash`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct AttrPath {
    pub items: ItemChain,
    pub leaf: Option<Tag>,
}

impl AttrPath {
    pub fn element(items: &[(Tag, usize)], tag: Tag) -> Self {
        Self {
            items: items.to_vec(),
            leaf: Some(tag),
        }
    }

    pub fn item(items: &[(Tag, usize)], seq: Tag, index: usize) -> Self {
        let mut items = items.to_vec();
        items.push((seq, index));
        Self { items, leaf: None }
    }

    pub fn is_item(&self) -> bool {
        self.leaf.is_none() && !self.items.is_empty()
    }

    /// The data set this row belongs to: the holder of an element, or the
    /// item a sequence-item row *is*.
    pub fn dataset(&self) -> &[(Tag, usize)] {
        &self.items
    }

    /// For an item row: the sequence holding it, as an element path, and the
    /// item's index. `None` for element rows.
    pub fn as_item(&self) -> Option<(AttrPath, usize)> {
        if !self.is_item() {
            return None;
        }
        let (&(seq, index), parent) = self.items.split_last()?;
        Some((AttrPath::element(parent, seq), index))
    }

    /// Shift the index of item `(seq_path, i)` for every `i >= from` by
    /// `delta`, when this path runs through it. Keeps path-keyed UI state
    /// (expansion, selection) attached to the same items when an item is
    /// inserted or removed before them. Returns `None` when this path lies
    /// inside the removed item itself.
    pub fn shifted(&self, seq_path: &AttrPath, from: usize, delta: isize) -> Option<AttrPath> {
        let Some(seq) = seq_path.leaf else {
            return Some(self.clone());
        };
        let depth = seq_path.items.len();
        if self.items.len() <= depth || self.items[..depth] != seq_path.items[..] {
            return Some(self.clone());
        }
        let (tag, index) = self.items[depth];
        if tag != seq || index < from {
            return Some(self.clone());
        }
        let moved = index as isize + delta;
        if moved < from as isize {
            return None; // inside the removed item
        }
        let mut out = self.clone();
        out.items[depth].1 = moved as usize;
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

/// One undoable change. [`apply`] returns the operation that undoes it.
#[derive(Debug, Clone)]
pub enum EditOp {
    /// Insert `element` into the data set at `dataset`, replacing any element
    /// with the same tag.
    Put {
        dataset: ItemChain,
        element: InMemElement,
    },
    /// Remove the element `tag` from the data set at `dataset`.
    Remove { dataset: ItemChain, tag: Tag },
    /// Insert `item` into the sequence `seq` at `index` (`index == len`
    /// appends).
    InsertItem {
        seq: AttrPath,
        index: usize,
        item: InMemDicomObject,
    },
    /// Remove item `index` of the sequence `seq`.
    RemoveItem { seq: AttrPath, index: usize },
    /// Move item `from` of the sequence `seq` to position `to`.
    MoveItem {
        seq: AttrPath,
        from: usize,
        to: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditError(pub String);

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(msg: impl Into<String>) -> Result<T, EditError> {
    Err(EditError(msg.into()))
}

/// Run `f` on the data set at `chain`.
///
/// Every sequence on the way is rebuilt with **undefined length**: dicom-rs
/// resets element and data set lengths along an edit, but a sequence read with
/// an explicit length keeps it when only its items change, and would then be
/// written with a length that no longer matches its content.
fn with_dataset<R>(
    obj: &mut InMemDicomObject,
    chain: &[(Tag, usize)],
    f: &mut dyn FnMut(&mut InMemDicomObject) -> Result<R, EditError>,
) -> Result<R, EditError> {
    let Some((&(seq, index), rest)) = chain.split_first() else {
        return f(obj);
    };
    let mut out: Option<Result<R, EditError>> = None;
    let found = obj.update_value(seq, |value| {
        let Value::Sequence(sequence) = value else {
            out = Some(err(format!("{seq} is not a sequence")));
            return;
        };
        let mut items = std::mem::take(sequence.items_mut());
        out = Some(match items.get_mut(index) {
            Some(item) => with_dataset(item, rest, f),
            None => err(format!("{seq} has no item {}", index + 1)),
        });
        *value = Value::Sequence(DataSetSequence::new(items, Length::UNDEFINED));
    });
    if !found {
        return err(format!("{seq} not found"));
    }
    out.unwrap_or_else(|| err("internal: sequence not visited"))
}

/// Run `f` on the items of the sequence at `seq` (an element path).
fn with_items<R>(
    obj: &mut InMemDicomObject,
    seq: &AttrPath,
    f: &mut dyn FnMut(&mut Vec<InMemDicomObject>) -> Result<R, EditError>,
) -> Result<R, EditError> {
    let Some(tag) = seq.leaf else {
        return err("not a sequence");
    };
    with_dataset(obj, &seq.items, &mut |ds| {
        let mut out: Option<Result<R, EditError>> = None;
        let found = ds.update_value(tag, |value| {
            let Value::Sequence(sequence) = value else {
                out = Some(err(format!("{tag} is not a sequence")));
                return;
            };
            let mut items: Vec<InMemDicomObject> =
                std::mem::take(sequence.items_mut()).into_iter().collect();
            out = Some(f(&mut items));
            *value = Value::Sequence(DataSetSequence::new(items, Length::UNDEFINED));
        });
        if !found {
            return err(format!("{tag} not found"));
        }
        out.unwrap_or_else(|| err("internal: sequence not visited"))
    })
}

/// Apply `op` to `obj` and return the operation that undoes it. On error,
/// `obj` is unchanged.
pub fn apply(obj: &mut InMemDicomObject, op: EditOp) -> Result<EditOp, EditError> {
    match op {
        EditOp::Put { dataset, element } => {
            let tag = element.tag();
            let mut element = Some(element);
            let old = with_dataset(obj, &dataset, &mut |ds| {
                Ok(ds.put(element.take().expect("put once")))
            })?;
            Ok(match old {
                Some(old) => EditOp::Put {
                    dataset,
                    element: old,
                },
                None => EditOp::Remove { dataset, tag },
            })
        }
        EditOp::Remove { dataset, tag } => {
            let old = with_dataset(obj, &dataset, &mut |ds| {
                ds.take(tag)
                    .ok_or_else(|| EditError(format!("{tag} not found")))
            })?;
            Ok(EditOp::Put {
                dataset,
                element: old,
            })
        }
        EditOp::InsertItem { seq, index, item } => {
            let mut item = Some(item);
            with_items(obj, &seq, &mut |items| {
                if index > items.len() {
                    return err(format!("no position {} in the sequence", index + 1));
                }
                items.insert(index, item.take().expect("insert once"));
                Ok(())
            })?;
            Ok(EditOp::RemoveItem { seq, index })
        }
        EditOp::RemoveItem { seq, index } => {
            let item = with_items(obj, &seq, &mut |items| {
                if index >= items.len() {
                    return err(format!("no item {} in the sequence", index + 1));
                }
                Ok(items.remove(index))
            })?;
            Ok(EditOp::InsertItem { seq, index, item })
        }
        EditOp::MoveItem { seq, from, to } => {
            with_items(obj, &seq, &mut |items| {
                if from >= items.len() || to >= items.len() {
                    return err("item position out of range");
                }
                let item = items.remove(from);
                items.insert(to, item);
                Ok(())
            })?;
            Ok(EditOp::MoveItem {
                seq,
                from: to,
                to: from,
            })
        }
    }
}

/// The element at `path`, if there is one.
pub fn element_at<'a>(obj: &'a InMemDicomObject, path: &AttrPath) -> Option<&'a InMemElement> {
    let ds = dataset_at(obj, &path.items)?;
    ds.get(path.leaf?)
}

/// The data set at `chain`.
pub fn dataset_at<'a>(
    obj: &'a InMemDicomObject,
    chain: &[(Tag, usize)],
) -> Option<&'a InMemDicomObject> {
    let mut ds = obj;
    for &(seq, index) in chain {
        ds = ds.get(seq)?.items()?.get(index)?;
    }
    Some(ds)
}

// ---------------------------------------------------------------------------
// Building elements and items
// ---------------------------------------------------------------------------

/// A copy of `item` with every value stripped: primitives become zero-length
/// with the same tag and VR, and every nested sequence keeps **one** stripped
/// item as a template of its shape (or none, if it had none) — plan-55
/// decision 6.
pub fn strip_item(item: &InMemDicomObject) -> InMemDicomObject {
    let mut out = InMemDicomObject::new_empty();
    for elem in item.iter() {
        let tag = elem.tag();
        let stripped: InMemElement = match elem.value() {
            Value::Sequence(seq) => {
                let template: Vec<InMemDicomObject> =
                    seq.items().first().map(strip_item).into_iter().collect();
                DataElement::new(tag, VR::SQ, DataSetSequence::from(template))
            }
            Value::Primitive(_) | Value::PixelSequence(_) => {
                DataElement::new(tag, elem.vr(), PrimitiveValue::Empty)
            }
        };
        out.put(stripped);
    }
    out
}

/// A new sequence element holding `items`.
pub fn sequence_element(tag: Tag, items: Vec<InMemDicomObject>) -> InMemElement {
    DataElement::new(tag, VR::SQ, DataSetSequence::from(items))
}

/// The VR the standard dictionary gives `tag`, if it gives exactly one.
pub fn dictionary_vr(tag: Tag) -> Option<VR> {
    StandardDataDictionary
        .by_tag(tag)
        .and_then(|e| e.vr().exact())
}

/// The keyword the standard dictionary gives `tag`.
pub fn dictionary_keyword(tag: Tag) -> Option<&'static str> {
    StandardDataDictionary.by_tag(tag).map(|e| e.alias())
}

/// Parse `(gggg,eeee)`, `gggg,eeee` or `ggggeeee` (hex), or a dictionary
/// keyword.
pub fn parse_tag(s: &str) -> Result<Tag, String> {
    let s = s.trim();
    let hex = s.trim_start_matches('(').trim_end_matches(')');
    let parts: Vec<&str> = if hex.contains(',') {
        hex.split(',').map(str::trim).collect()
    } else if hex.len() == 8 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        vec![&hex[..4], &hex[4..]]
    } else {
        return StandardDataDictionary
            .by_name(s)
            .map(|e| e.tag.inner())
            .ok_or_else(|| format!("unknown tag or keyword: {s}"));
    };
    if parts.len() != 2 {
        return Err("tag must be (gggg,eeee)".to_owned());
    }
    let group = u16::from_str_radix(parts[0], 16).map_err(|_| "invalid group".to_owned())?;
    let element = u16::from_str_radix(parts[1], 16).map_err(|_| "invalid element".to_owned())?;
    Ok(Tag(group, element))
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// How binary values (OB/OW/OL/OV/UN) are written as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NumberBase {
    #[default]
    Dec,
    Hex,
}

/// VRs whose value is a single string that may contain `\` literally.
fn is_single_text(vr: VR) -> bool {
    matches!(vr, VR::LT | VR::ST | VR::UT | VR::UR)
}

pub fn is_text_vr(vr: VR) -> bool {
    matches!(
        vr,
        VR::AE
            | VR::AS
            | VR::CS
            | VR::DA
            | VR::DS
            | VR::DT
            | VR::IS
            | VR::LO
            | VR::LT
            | VR::PN
            | VR::SH
            | VR::ST
            | VR::TM
            | VR::UC
            | VR::UI
            | VR::UR
            | VR::UT
    )
}

/// Binary VRs edited as lists of numbers.
pub fn is_binary_vr(vr: VR) -> bool {
    matches!(
        vr,
        VR::OB | VR::OW | VR::OL | VR::OV | VR::OF | VR::OD | VR::UN
    )
}

/// The text the editor starts from for `value` under `vr`.
pub fn value_text(vr: VR, value: &PrimitiveValue, base: NumberBase) -> String {
    if base == NumberBase::Hex {
        let join = |v: Vec<String>| v.join("\\");
        match (vr, value) {
            (VR::OB | VR::UN, PrimitiveValue::U8(b)) => {
                return b
                    .iter()
                    .map(|x| format!("{x:02X}"))
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            (_, PrimitiveValue::U16(v)) => {
                return join(v.iter().map(|x| format!("{x:04X}")).collect());
            }
            (_, PrimitiveValue::U32(v)) => {
                return join(v.iter().map(|x| format!("{x:08X}")).collect());
            }
            (_, PrimitiveValue::U64(v)) => {
                return join(v.iter().map(|x| format!("{x:016X}")).collect());
            }
            _ => {}
        }
    }
    value.to_str().into_owned()
}

fn split_values(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\\').collect()
    }
}

fn parse_list<T: std::str::FromStr>(text: &str, what: &str) -> Result<Vec<T>, String> {
    split_values(text)
        .into_iter()
        .enumerate()
        .map(|(i, v)| {
            v.trim()
                .parse::<T>()
                .map_err(|_| format!("value {}: `{}` is not {what}", i + 1, v.trim()))
        })
        .collect()
}

fn parse_hex_list<T>(
    text: &str,
    what: &str,
    from: fn(&str, u32) -> Result<T, std::num::ParseIntError>,
) -> Result<Vec<T>, String> {
    split_values(text)
        .into_iter()
        .enumerate()
        .map(|(i, v)| {
            let v = v.trim().trim_start_matches("0x").trim_start_matches("0X");
            from(v, 16).map_err(|_| format!("value {}: `{v}` is not {what} (hex)", i + 1))
        })
        .collect()
}

fn parse_bytes(text: &str, base: NumberBase) -> Result<Vec<u8>, String> {
    match base {
        NumberBase::Dec => parse_list::<u8>(text, "a byte (0–255)"),
        NumberBase::Hex => text
            .split(|c: char| c.is_whitespace() || c == '\\' || c == ',')
            .filter(|s| !s.is_empty())
            .enumerate()
            .map(|(i, v)| {
                let v = v.trim_start_matches("0x").trim_start_matches("0X");
                u8::from_str_radix(v, 16)
                    .map_err(|_| format!("byte {}: `{v}` is not a hex byte", i + 1))
            })
            .collect(),
    }
}

fn parse_at(text: &str) -> Result<Vec<Tag>, String> {
    split_values(text)
        .into_iter()
        .map(|v| {
            let v = v.trim();
            let hex = v
                .trim_start_matches('(')
                .trim_end_matches(')')
                .replace(',', "");
            if hex.len() != 8 {
                return Err(format!("`{v}` is not a tag (gggg,eeee)"));
            }
            let g = u16::from_str_radix(&hex[..4], 16);
            let e = u16::from_str_radix(&hex[4..], 16);
            match (g, e) {
                (Ok(g), Ok(e)) => Ok(Tag(g, e)),
                _ => Err(format!("`{v}` is not a tag (gggg,eeee)")),
            }
        })
        .collect()
}

/// Parse editor text into the **typed** value for `vr`. Errors only when the
/// text cannot be encoded under that VR at all; everything else is a
/// [`value_warnings`] matter.
pub fn parse_value(vr: VR, text: &str, base: NumberBase) -> Result<PrimitiveValue, String> {
    if text.is_empty() {
        return Ok(PrimitiveValue::Empty);
    }
    let hex = base == NumberBase::Hex;
    Ok(match vr {
        _ if is_single_text(vr) => PrimitiveValue::from(text.to_owned()),
        _ if is_text_vr(vr) => {
            PrimitiveValue::Strs(split_values(text).into_iter().map(str::to_owned).collect())
        }
        VR::US => PrimitiveValue::U16(parse_list(text, "an unsigned 16-bit integer")?.into()),
        VR::SS => PrimitiveValue::I16(parse_list(text, "a signed 16-bit integer")?.into()),
        VR::UL => PrimitiveValue::U32(parse_list(text, "an unsigned 32-bit integer")?.into()),
        VR::SL => PrimitiveValue::I32(parse_list(text, "a signed 32-bit integer")?.into()),
        VR::UV => PrimitiveValue::U64(parse_list(text, "an unsigned 64-bit integer")?.into()),
        VR::SV => PrimitiveValue::I64(parse_list(text, "a signed 64-bit integer")?.into()),
        VR::FL | VR::OF => PrimitiveValue::F32(parse_list(text, "a number")?.into()),
        VR::FD | VR::OD => PrimitiveValue::F64(parse_list(text, "a number")?.into()),
        VR::AT => PrimitiveValue::Tags(parse_at(text)?.into()),
        VR::OB | VR::UN => PrimitiveValue::U8(parse_bytes(text, base)?.into()),
        VR::OW if hex => {
            PrimitiveValue::U16(parse_hex_list(text, "a 16-bit word", u16::from_str_radix)?.into())
        }
        VR::OW => PrimitiveValue::U16(parse_list(text, "a 16-bit word")?.into()),
        VR::OL if hex => {
            PrimitiveValue::U32(parse_hex_list(text, "a 32-bit word", u32::from_str_radix)?.into())
        }
        VR::OL => PrimitiveValue::U32(parse_list(text, "a 32-bit word")?.into()),
        VR::OV if hex => {
            PrimitiveValue::U64(parse_hex_list(text, "a 64-bit word", u64::from_str_radix)?.into())
        }
        VR::OV => PrimitiveValue::U64(parse_list(text, "a 64-bit word")?.into()),
        VR::SQ => return Err("a sequence has no text value".to_owned()),
        other => return Err(format!("VR {other} cannot be edited as text")),
    })
}

/// The data set's Specific Character Set, if it declares one.
pub fn declared_charset(obj: &InMemDicomObject) -> Option<String> {
    obj.get(TAG_SPECIFIC_CHARACTER_SET)
        .and_then(|e| e.value().to_str().ok().map(|s| s.into_owned()))
}

/// A hard error when `text` (for a text VR) cannot be encoded in the data
/// set's character set. Code extensions (multi-valued `ISO 2022`) are not
/// checked here: dicom-rs encodes those itself, and refusing valid text would
/// be worse than letting the writer decide.
pub fn charset_error(vr: VR, text: &str, charset: Option<&str>) -> Option<String> {
    if !is_text_vr(vr) || text.is_ascii() {
        return None;
    }
    let declared = charset.unwrap_or("").trim();
    if declared.is_empty() || declared.contains('\\') {
        // The default repertoire is lenient in dicom-rs: it writes the text,
        // so that is a conformance warning (`charset_warning`), not an error.
        return None;
    }
    let codec = SpecificCharacterSet::from_code(declared)?;
    match codec.encode(text) {
        Ok(_) => None,
        Err(_) => Some(format!(
            "Cannot be encoded in the data set's character set ({declared}). \
             Change Specific Character Set (0008,0005) first."
        )),
    }
}

/// A warning for non-ASCII text in a data set that declares no character set:
/// it will be written, but the standard's default repertoire is ASCII.
pub fn charset_warning(vr: VR, text: &str, charset: Option<&str>) -> Option<String> {
    let declared = charset.unwrap_or("").trim();
    (is_text_vr(vr) && !text.is_ascii() && (declared.is_empty() || declared == "ISO_IR 6")).then(
        || {
            "Non-ASCII text, but the data set declares no Specific Character Set (0008,0005)"
                .to_owned()
        },
    )
}

/// Conformance warnings for `text` under `vr`. Never blocking.
pub fn value_warnings(vr: VR, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let values = if is_single_text(vr) {
        vec![text]
    } else {
        split_values(text)
    };
    let max_len = match vr {
        VR::AE | VR::CS | VR::DS | VR::SH => Some(16),
        VR::IS => Some(12),
        VR::AS => Some(4),
        VR::LO => Some(64),
        VR::UI => Some(64),
        VR::ST => Some(1024),
        VR::LT => Some(10240),
        VR::PN => Some(64 * 3 + 2),
        _ => None,
    };
    for (i, v) in values.iter().enumerate() {
        let n = i + 1;
        if let Some(max) = max_len
            && v.chars().count() > max
        {
            out.push(format!("value {n}: longer than {max} characters"));
        }
        match vr {
            VR::DA if !(v.len() == 8 && v.chars().all(|c| c.is_ascii_digit())) => {
                out.push(format!("value {n}: DA is YYYYMMDD"));
            }
            VR::DA if !valid_date(v) => out.push(format!("value {n}: not a calendar date")),
            VR::TM if !valid_time(v) => out.push(format!("value {n}: TM is HH[MM[SS[.F{{1,6}}]]]")),
            VR::DT
                if !(v.len() >= 4
                    && v.chars().all(|c| c.is_ascii_digit() || "+-.".contains(c))) =>
            {
                out.push(format!(
                    "value {n}: DT is YYYY[MM[DD[HH[MM[SS[.F]]]]]][&ZZXX]"
                ));
            }
            VR::AS if !valid_age(v) => {
                out.push(format!("value {n}: AS is nnnD, nnnW, nnnM or nnnY"))
            }
            VR::DS if v.trim().parse::<f64>().is_err() => {
                out.push(format!("value {n}: not a decimal number"));
            }
            VR::IS if v.trim().parse::<i64>().is_err() => {
                out.push(format!("value {n}: not an integer"));
            }
            VR::UI => {
                if !v.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    out.push(format!("value {n}: UI allows only digits and '.'"));
                } else if v
                    .split('.')
                    .any(|c| c.is_empty() || (c.len() > 1 && c.starts_with('0')))
                {
                    out.push(format!("value {n}: empty component or leading zero"));
                }
            }
            VR::CS
                if !v.chars().all(|c| {
                    c.is_ascii_uppercase() || c.is_ascii_digit() || c == ' ' || c == '_'
                }) =>
            {
                out.push(format!("value {n}: CS allows A–Z, 0–9, space and _"));
            }
            VR::PN => {
                let groups: Vec<&str> = v.split('=').collect();
                if groups.len() > 3 {
                    out.push(format!("value {n}: more than 3 component groups"));
                }
                if groups.iter().any(|g| g.split('^').count() > 5) {
                    out.push(format!("value {n}: more than 5 name components"));
                }
            }
            _ => {}
        }
    }
    out
}

fn valid_date(v: &str) -> bool {
    let (Ok(m), Ok(d)) = (v[4..6].parse::<u32>(), v[6..8].parse::<u32>()) else {
        return false;
    };
    (1..=12).contains(&m) && (1..=31).contains(&d)
}

fn valid_time(v: &str) -> bool {
    let (hms, frac) = match v.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (v, None),
    };
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if !digits(hms) || !matches!(hms.len(), 2 | 4 | 6) {
        return false;
    }
    if let Some(f) = frac
        && (hms.len() != 6 || !digits(f) || f.len() > 6)
    {
        return false;
    }
    let part = |i: usize| hms.get(i..i + 2).and_then(|p| p.parse::<u32>().ok());
    part(0).is_some_and(|h| h < 24)
        && part(2).is_none_or(|m| m < 60)
        && part(4).is_none_or(|s| s < 61)
}

fn valid_age(v: &str) -> bool {
    v.len() == 4
        && v[..3].chars().all(|c| c.is_ascii_digit())
        && matches!(&v[3..], "D" | "W" | "M" | "Y")
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_object::FileMetaTableBuilder;

    const SEQ: Tag = Tag(0x3006, 0x0020); // StructureSetROISequence
    const NESTED: Tag = Tag(0x3006, 0x0040); // ContourSequence
    const ROI_NAME: Tag = Tag(0x3006, 0x0026);
    const ROI_NUMBER: Tag = Tag(0x3006, 0x0022);

    fn item(name: &str, nested: usize) -> InMemDicomObject {
        let mut it = InMemDicomObject::new_empty();
        it.put(DataElement::new(ROI_NAME, VR::LO, name));
        it.put(DataElement::new(ROI_NUMBER, VR::IS, "1"));
        if nested > 0 {
            let inner: Vec<InMemDicomObject> =
                (0..nested).map(|i| item(&format!("in{i}"), 0)).collect();
            it.put(sequence_element(NESTED, inner));
        }
        it
    }

    fn object() -> InMemDicomObject {
        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(Tag(0x0010, 0x0010), VR::PN, "Doe^John"));
        obj.put(sequence_element(SEQ, vec![item("A", 2), item("B", 0)]));
        obj
    }

    fn name_at(obj: &InMemDicomObject, chain: &[(Tag, usize)]) -> String {
        element_at(obj, &AttrPath::element(chain, ROI_NAME))
            .map(|e| e.value().to_str().unwrap().trim().to_owned())
            .unwrap_or_default()
    }

    /// Serialize, for "undo restores an identical object".
    fn bytes(obj: &InMemDicomObject) -> Vec<u8> {
        let file = obj
            .clone()
            .with_meta(
                FileMetaTableBuilder::new()
                    .transfer_syntax("1.2.840.10008.1.2.1")
                    .media_storage_sop_class_uid("1.2.3")
                    .media_storage_sop_instance_uid("1.2.3.4"),
            )
            .unwrap();
        let mut out = Vec::new();
        file.write_all(&mut out).unwrap();
        out
    }

    #[test]
    fn put_at_depth_three_and_undo() {
        let mut obj = object();
        let before = bytes(&obj);
        let chain = vec![(SEQ, 0), (NESTED, 1)];
        let undo = apply(
            &mut obj,
            EditOp::Put {
                dataset: chain.clone(),
                element: DataElement::new(ROI_NAME, VR::LO, "changed"),
            },
        )
        .unwrap();
        assert_eq!(name_at(&obj, &chain), "changed");
        apply(&mut obj, undo).unwrap();
        assert_eq!(bytes(&obj), before);
    }

    #[test]
    fn put_new_element_inside_an_item_undoes_by_removal() {
        let mut obj = object();
        let tag = Tag(0x3006, 0x0028); // ROIDescription
        let undo = apply(
            &mut obj,
            EditOp::Put {
                dataset: vec![(SEQ, 1)],
                element: DataElement::new(tag, VR::ST, "new"),
            },
        )
        .unwrap();
        assert!(matches!(undo, EditOp::Remove { tag: t, .. } if t == tag));
        apply(&mut obj, undo).unwrap();
        assert!(element_at(&obj, &AttrPath::element(&[(SEQ, 1)], tag)).is_none());
    }

    #[test]
    fn remove_and_undo_restores_the_whole_sequence() {
        let mut obj = object();
        let before = bytes(&obj);
        let undo = apply(
            &mut obj,
            EditOp::Remove {
                dataset: vec![],
                tag: SEQ,
            },
        )
        .unwrap();
        assert!(obj.get(SEQ).is_none());
        apply(&mut obj, undo).unwrap();
        assert_eq!(bytes(&obj), before);
    }

    #[test]
    fn item_insert_copy_template_empty_remove_move() {
        let mut obj = object();
        let before = bytes(&obj);
        let seq = AttrPath::element(&[], SEQ);
        let original = dataset_at(&obj, &[(SEQ, 0)]).unwrap().clone();
        let mut undos = Vec::new();

        // (a) copy with values, after item 0
        undos.push(
            apply(
                &mut obj,
                EditOp::InsertItem {
                    seq: seq.clone(),
                    index: 1,
                    item: original.clone(),
                },
            )
            .unwrap(),
        );
        assert_eq!(name_at(&obj, &[(SEQ, 1)]), "A");
        assert_eq!(name_at(&obj, &[(SEQ, 2)]), "B");
        // (b) stripped copy at the end
        undos.push(
            apply(
                &mut obj,
                EditOp::InsertItem {
                    seq: seq.clone(),
                    index: 3,
                    item: strip_item(&original),
                },
            )
            .unwrap(),
        );
        assert_eq!(name_at(&obj, &[(SEQ, 3)]), "");
        // (c) empty item at the front
        undos.push(
            apply(
                &mut obj,
                EditOp::InsertItem {
                    seq: seq.clone(),
                    index: 0,
                    item: InMemDicomObject::new_empty(),
                },
            )
            .unwrap(),
        );
        assert_eq!(dataset_at(&obj, &[(SEQ, 0)]).unwrap().iter().count(), 0);
        undos.push(
            apply(
                &mut obj,
                EditOp::MoveItem {
                    seq: seq.clone(),
                    from: 3,
                    to: 0,
                },
            )
            .unwrap(),
        );
        assert_eq!(name_at(&obj, &[(SEQ, 0)]), "B");
        undos.push(
            apply(
                &mut obj,
                EditOp::RemoveItem {
                    seq: seq.clone(),
                    index: 0,
                },
            )
            .unwrap(),
        );
        assert_eq!(obj.get(SEQ).unwrap().items().unwrap().len(), 4);

        for undo in undos.into_iter().rev() {
            apply(&mut obj, undo).unwrap();
        }
        assert_eq!(bytes(&obj), before);
    }

    #[test]
    fn stripped_item_keeps_one_template_per_nested_sequence() {
        let stripped = strip_item(&item("A", 3));
        let name = stripped.get(ROI_NAME).unwrap();
        assert_eq!(name.vr(), VR::LO);
        assert!(name.value().to_str().unwrap().is_empty());
        let nested = stripped.get(NESTED).unwrap().items().unwrap();
        assert_eq!(nested.len(), 1, "one template item, not three");
        assert!(
            nested[0]
                .get(ROI_NAME)
                .unwrap()
                .value()
                .to_str()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_failed_op_leaves_the_object_unchanged() {
        let mut obj = object();
        let before = bytes(&obj);
        let res = apply(
            &mut obj,
            EditOp::RemoveItem {
                seq: AttrPath::element(&[], SEQ),
                index: 9,
            },
        );
        assert!(res.is_err());
        assert!(
            apply(
                &mut obj,
                EditOp::Remove {
                    dataset: vec![(SEQ, 7)],
                    tag: ROI_NAME
                }
            )
            .is_err()
        );
        assert_eq!(bytes(&obj), before);
    }

    #[test]
    fn an_edited_sequence_is_written_with_undefined_length() {
        // A sequence read with explicit lengths must not keep its old length
        // once an item inside it changes.
        let mut obj = object();
        let explicit = DataSetSequence::new(
            obj.get(SEQ).unwrap().items().unwrap().to_vec(),
            Length(1234),
        );
        obj.put(DataElement::new(SEQ, VR::SQ, explicit));
        apply(
            &mut obj,
            EditOp::Put {
                dataset: vec![(SEQ, 0)],
                element: DataElement::new(ROI_NAME, VR::LO, "x"),
            },
        )
        .unwrap();
        use dicom_core::header::HasLength;
        let seq = obj.get(SEQ).unwrap();
        assert!(seq.header().length().is_undefined());
        match seq.value() {
            Value::Sequence(s) => assert!(s.length().is_undefined()),
            _ => panic!("not a sequence"),
        }
    }

    #[test]
    fn binary_vrs_are_typed_not_text() {
        // The bug the first editor had: "512" in a US was stored as characters.
        let v = parse_value(VR::US, "512\\3", NumberBase::Dec).unwrap();
        assert_eq!(v, PrimitiveValue::U16([512, 3].as_slice().into()));
        assert_eq!(v.calculate_byte_len(), 4);
        assert!(parse_value(VR::US, "abc", NumberBase::Dec).is_err());
        assert!(parse_value(VR::US, "70000", NumberBase::Dec).is_err());
        assert_eq!(
            parse_value(VR::OB, "0A ff 10", NumberBase::Hex).unwrap(),
            PrimitiveValue::U8([10, 255, 16].as_slice().into())
        );
        assert_eq!(
            parse_value(VR::OW, "0x0102\\FFFF", NumberBase::Hex).unwrap(),
            PrimitiveValue::U16([0x0102, 0xFFFF].as_slice().into())
        );
        assert_eq!(
            parse_value(VR::AT, "(0010,0010)\\00100020", NumberBase::Dec).unwrap(),
            PrimitiveValue::Tags([Tag(0x0010, 0x0010), Tag(0x0010, 0x0020)].as_slice().into())
        );
        assert_eq!(
            parse_value(VR::LO, "", NumberBase::Dec).unwrap(),
            PrimitiveValue::Empty
        );
    }

    #[test]
    fn nonconformant_text_is_a_warning_not_an_error() {
        // Building deliberately broken objects is a test case (plan-55 Premise).
        assert!(parse_value(VR::DA, "20261399", NumberBase::Dec).is_ok());
        assert!(!value_warnings(VR::DA, "20261399").is_empty());
        assert!(value_warnings(VR::DA, "20261009").is_empty());
        assert!(!value_warnings(VR::UI, "1.02.3").is_empty());
        assert!(value_warnings(VR::UI, "1.2.840.10008").is_empty());
        assert!(!value_warnings(VR::CS, "lower").is_empty());
        assert!(value_warnings(VR::TM, "235959.123456").is_empty());
        assert!(!value_warnings(VR::TM, "2460").is_empty());
        // LT keeps backslashes as text: one value, not two.
        assert_eq!(
            parse_value(VR::LT, "a\\b", NumberBase::Dec).unwrap(),
            PrimitiveValue::from("a\\b".to_owned())
        );
    }

    #[test]
    fn charset_errors_only_when_not_encodable() {
        assert!(
            charset_error(VR::PN, "Müller", None).is_none(),
            "written, so not an error"
        );
        assert!(
            charset_warning(VR::PN, "Müller", None).is_some(),
            "but ASCII is the default"
        );
        assert!(charset_warning(VR::PN, "Müller", Some("ISO_IR 100")).is_none());
        assert!(charset_error(VR::PN, "Müller", Some("ISO_IR 100")).is_none());
        assert!(charset_error(VR::PN, "山田", Some("ISO_IR 100")).is_some());
        assert!(charset_error(VR::PN, "山田", Some("ISO_IR 192")).is_none());
        assert!(
            charset_error(VR::US, "Müller", None).is_none(),
            "not a text VR"
        );
    }

    #[test]
    fn shifting_paths_follows_inserted_and_removed_items() {
        let seq = AttrPath::element(&[], SEQ);
        let inside_2 = AttrPath::element(&[(SEQ, 2), (NESTED, 0)], ROI_NAME);
        // insert before item 2 → it becomes item 3
        let moved = inside_2.shifted(&seq, 1, 1).unwrap();
        assert_eq!(moved.items[0], (SEQ, 3));
        // remove item 2 → paths inside it are gone, later items move down
        assert_eq!(inside_2.shifted(&seq, 2, -1), None);
        let item_3 = AttrPath::item(&[], SEQ, 3);
        assert_eq!(
            item_3.shifted(&seq, 2, -1).unwrap(),
            AttrPath::item(&[], SEQ, 2)
        );
        // a path in another sequence is untouched
        let other = AttrPath::element(&[(Tag(0x0008, 0x1140), 2)], ROI_NAME);
        assert_eq!(other.shifted(&seq, 0, 1).unwrap(), other);
    }

    #[test]
    fn tags_parse_from_hex_and_keywords() {
        assert_eq!(parse_tag("(0010,0010)").unwrap(), Tag(0x0010, 0x0010));
        assert_eq!(parse_tag("00100020").unwrap(), Tag(0x0010, 0x0020));
        assert_eq!(parse_tag("PatientWeight").unwrap(), Tag(0x0010, 0x1030));
        assert!(parse_tag("NoSuchKeyword").is_err());
        assert_eq!(dictionary_vr(Tag(0x0010, 0x1030)), Some(VR::DS));
    }
}
