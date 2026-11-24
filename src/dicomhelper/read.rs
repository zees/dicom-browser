//! Lenient attribute reads from a data set (plan-77 phase 4).
//!
//! One definition of each helper the parsers use. Every read degrades instead
//! of failing: an absent element, a sequence where a value was expected, or a
//! value that does not convert all answer "nothing" (`""`, `None`, `&[]`).
//! The caller decides whether that is worth a `warn!`.
//!
//! The behaviour chosen where the per-file copies differed is recorded in
//! `src/doc/plan-77-maintainability.md` §7 (phase 4).

use dicom_core::Tag;
use dicom_core::value::Value;
use dicom_object::mem::InMemDicomObject;

/// The element's value as one string, trimmed: leading and trailing
/// whitespace and NUL padding removed, multiple values joined with `\`.
/// `""` when the element is absent or not a primitive value (a sequence).
///
/// Takes `&InMemDicomObject`; a `&DefaultDicomObject` coerces to it.
pub fn prim_str(obj: &InMemDicomObject, tag: Tag) -> String {
    match obj.get(tag).map(|e| e.value()) {
        Some(Value::Primitive(pv)) => trim_value(&pv.to_str()).to_owned(),
        _ => String::new(),
    }
}

/// [`prim_str`], but `None` for an absent, non-primitive or empty value.
pub fn str_at(obj: &InMemDicomObject, tag: Tag) -> Option<String> {
    Some(prim_str(obj, tag)).filter(|s| !s.is_empty())
}

/// The items of a sequence element; empty when the element is absent or not
/// a sequence.
pub fn sequence_items(obj: &InMemDicomObject, tag: Tag) -> &[InMemDicomObject] {
    match obj.get(tag).map(|e| e.value()) {
        Some(Value::Sequence(seq)) => seq.items(),
        _ => &[],
    }
}

/// The element's (first) value as an integer, from a binary or a string VR.
/// Narrow with `try_from` at the call site: a value out of the target range
/// is then `None`, as it would be with a narrower conversion here.
pub fn int_at(obj: &InMemDicomObject, tag: Tag) -> Option<i64> {
    obj.get(tag)?.to_int::<i64>().ok()
}

/// The element's (first) value as a float, from a binary or a string VR.
pub fn float_at(obj: &InMemDicomObject, tag: Tag) -> Option<f64> {
    obj.get(tag)?.to_float64().ok()
}

/// All of the element's values as floats, from a binary or a string VR.
/// `None` when the element is absent or any value does not convert — never a
/// list with a bad value silently left out, which would shift every value
/// after it.
pub fn floats_at(obj: &InMemDicomObject, tag: Tag) -> Option<Vec<f64>> {
    obj.get(tag)?.to_multi_float64().ok()
}

fn trim_value(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\0')
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::{DataSetSequence, PrimitiveValue};
    use dicom_core::{DataElement, VR};
    use dicom_dictionary_std::tags;

    const STR: Tag = Tag(0x0008, 0x103E);
    const MULTI: Tag = Tag(0x0020, 0x0037);
    const INT: Tag = Tag(0x0028, 0x0010);
    const SEQ: Tag = Tag(0x0008, 0x1115);
    const ABSENT: Tag = Tag(0x0010, 0x0010);

    fn obj() -> InMemDicomObject {
        let mut o = InMemDicomObject::new_empty();
        o.put(DataElement::new(
            STR,
            VR::LO,
            PrimitiveValue::from(" CT head \0"),
        ));
        o.put(DataElement::new(
            MULTI,
            VR::DS,
            PrimitiveValue::Strs(["1", "0 ", "-0.5"].map(String::from).into_iter().collect()),
        ));
        o.put(DataElement::new(INT, VR::US, PrimitiveValue::from(512_u16)));
        let mut item = InMemDicomObject::new_empty();
        item.put(DataElement::new(STR, VR::LO, PrimitiveValue::from("inner")));
        o.put(DataElement::new(
            SEQ,
            VR::SQ,
            DataSetSequence::from(vec![item]),
        ));
        o
    }

    #[test]
    fn strings_are_trimmed_of_spaces_and_nul_padding_at_both_ends() {
        assert_eq!(prim_str(&obj(), STR), "CT head");
        assert_eq!(str_at(&obj(), STR).as_deref(), Some("CT head"));
    }

    #[test]
    fn multiple_values_are_joined_with_a_backslash() {
        assert_eq!(prim_str(&obj(), MULTI), "1\\0\\-0.5");
    }

    #[test]
    fn absent_or_sequence_or_empty_is_nothing() {
        let mut o = obj();
        o.put(DataElement::new(ABSENT, VR::PN, PrimitiveValue::from("  ")));
        assert_eq!(prim_str(&o, tags::MODALITY), "");
        assert_eq!(prim_str(&o, SEQ), "", "a sequence has no string value");
        assert_eq!(str_at(&o, ABSENT), None, "blank is not a value");
        assert_eq!(str_at(&o, tags::MODALITY), None);
    }

    #[test]
    fn sequence_items_are_the_items_or_empty() {
        let o = obj();
        let items = sequence_items(&o, SEQ);
        assert_eq!(items.len(), 1);
        assert_eq!(prim_str(&items[0], STR), "inner");
        assert!(sequence_items(&o, ABSENT).is_empty());
        assert!(
            sequence_items(&o, STR).is_empty(),
            "a value is not a sequence"
        );
    }

    #[test]
    fn numbers_read_from_binary_and_string_values() {
        let o = obj();
        assert_eq!(int_at(&o, INT), Some(512));
        assert_eq!(float_at(&o, INT), Some(512.0));
        assert_eq!(float_at(&o, MULTI), Some(1.0), "the first value");
        assert_eq!(floats_at(&o, MULTI), Some(vec![1.0, 0.0, -0.5]));
        assert_eq!(int_at(&o, ABSENT), None);
        assert_eq!(int_at(&o, STR), None, "not a number");
        assert_eq!(floats_at(&o, SEQ), None);
    }

    #[test]
    fn one_bad_value_fails_the_whole_list() {
        let mut o = obj();
        o.put(DataElement::new(
            MULTI,
            VR::DS,
            PrimitiveValue::Strs(["1", "x", "2"].map(String::from).into_iter().collect()),
        ));
        assert_eq!(floats_at(&o, MULTI), None);
    }
}
