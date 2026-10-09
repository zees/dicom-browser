//! DICOM attribute diff model + merge algorithm.
//!
//! Pure logic: pairs the attribute trees of two DICOM objects and classifies
//! each field as same / different / expected-different / missing. The rendering
//! of the resulting [`DiffRow`] tree lives in `ui::diff_viewer`.

use dicom_core::Tag;

use crate::dicomhelper::dicom_file::{AttrNode, NodeValue};

#[derive(Clone)]
pub struct AttrValue {
    pub name: String,
    pub vr: String,
    pub vm: String,
    pub value: String,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum FieldStatus {
    Same,
    Different,
    ExpectedDifferent,
    Missing,
}

pub struct DiffRow {
    pub tag: Tag,
    pub left: Option<AttrValue>,
    pub right: Option<AttrValue>,
    pub name_status: FieldStatus,
    pub vr_status: FieldStatus,
    pub vm_status: FieldStatus,
    pub value_status: FieldStatus,
    pub children: Vec<DiffRow>,
    /// View state: whether this row's children are expanded. Toggled by the
    /// renderer; kept on the row so the tree is self-contained.
    pub expanded: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
enum NodeMatchKey {
    Tag(Tag),
    SequenceItem(usize),
    /// Embedded-document nodes (XML/JSON/YAML) carry no DICOM tag; they are
    /// matched by a hash of their keyword (element name, object key, `[i]`)
    /// so like-named nodes pair up across the two files.
    Embedded(u64),
}

/// FNV-1a hash of a string, used to build a `Copy` match key for
/// embedded-document nodes.
fn hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Pair the two attribute-node lists and produce the classified diff rows.
pub fn merge_nodes(left: &[AttrNode], right: &[AttrNode]) -> Vec<DiffRow> {
    let mut pairs: Vec<(Option<&AttrNode>, Option<&AttrNode>, NodeMatchKey)> = Vec::new();
    let mut right_used = vec![false; right.len()];

    for left_node in left {
        let key = node_key(left_node);
        let mut match_idx: Option<usize> = None;
        for (idx, right_node) in right.iter().enumerate() {
            if !right_used[idx] && node_key(right_node) == key {
                match_idx = Some(idx);
                break;
            }
        }
        if let Some(idx) = match_idx {
            right_used[idx] = true;
            pairs.push((Some(left_node), Some(&right[idx]), key));
        } else {
            pairs.push((Some(left_node), None, key));
        }
    }

    for (idx, right_node) in right.iter().enumerate() {
        if !right_used[idx] {
            pairs.push((None, Some(right_node), node_key(right_node)));
        }
    }

    pairs.sort_by_key(|(_, _, key)| *key);

    pairs
        .into_iter()
        .map(|(left_node, right_node, _)| {
            let tag = left_node
                .map(|n| n.tag)
                .or_else(|| right_node.map(|n| n.tag))
                .unwrap_or(Tag(0, 0));
            let left_attr = left_node.map(attr_value_from_node);
            let right_attr = right_node.map(attr_value_from_node);
            let expected = is_expected_difference(tag);

            let (name_status, vr_status, vm_status, value_status) =
                match (left_attr.as_ref(), right_attr.as_ref()) {
                    (Some(l), Some(r)) => {
                        let diff_kind = if expected {
                            FieldStatus::ExpectedDifferent
                        } else {
                            FieldStatus::Different
                        };
                        (
                            if l.name == r.name {
                                FieldStatus::Same
                            } else {
                                diff_kind
                            },
                            if l.vr == r.vr {
                                FieldStatus::Same
                            } else {
                                diff_kind
                            },
                            if l.vm == r.vm {
                                FieldStatus::Same
                            } else {
                                diff_kind
                            },
                            if l.value == r.value {
                                FieldStatus::Same
                            } else {
                                diff_kind
                            },
                        )
                    }
                    _ => (
                        FieldStatus::Missing,
                        FieldStatus::Missing,
                        FieldStatus::Missing,
                        FieldStatus::Missing,
                    ),
                };

            let left_children: &[AttrNode] =
                left_node.map(|n| n.children.as_slice()).unwrap_or(&[]);
            let right_children: &[AttrNode] =
                right_node.map(|n| n.children.as_slice()).unwrap_or(&[]);
            let children = merge_nodes(left_children, right_children);

            let mut name_status = name_status;
            let mut value_status = value_status;
            if !children.is_empty() {
                let nested = aggregate_children_status(&children);
                if name_status == FieldStatus::Same {
                    name_status = nested;
                }
                if value_status == FieldStatus::Same {
                    value_status = nested;
                }
            }

            DiffRow {
                tag,
                left: left_attr,
                right: right_attr,
                name_status,
                vr_status,
                vm_status,
                value_status,
                expanded: false,
                children,
            }
        })
        .collect()
}

/// One line per difference between two trees of the *same* object — the
/// attribute editor's save review (plan-55 §7.1). Paths read
/// `Sequence › Item 2 › Keyword`; values are shortened.
pub fn change_lines(before: &[AttrNode], after: &[AttrNode]) -> Vec<String> {
    fn short(s: &str) -> String {
        const MAX: usize = 80;
        let s = s.replace(['\n', '\r'], " ");
        if s.chars().count() > MAX {
            format!("{}…", s.chars().take(MAX).collect::<String>())
        } else {
            s
        }
    }
    fn label(row: &DiffRow) -> String {
        let attr = row.right.as_ref().or(row.left.as_ref());
        let name = attr.map(|a| a.name.as_str()).unwrap_or_default();
        if name.starts_with("Item ") || name.is_empty() {
            if name.is_empty() {
                format!("({:04X},{:04X})", row.tag.group(), row.tag.element())
            } else {
                name.to_owned()
            }
        } else {
            name.to_owned()
        }
    }
    fn walk(rows: &[DiffRow], prefix: &str, out: &mut Vec<String>) {
        for row in rows {
            let here = if prefix.is_empty() {
                label(row)
            } else {
                format!("{prefix} › {}", label(row))
            };
            match (&row.left, &row.right) {
                (None, Some(r)) => out.push(format!("+ {here} = {}", short(&r.value))),
                (Some(l), None) => out.push(format!("− {here} (was {})", short(&l.value))),
                (Some(l), Some(r)) => {
                    let embedded = row
                        .children
                        .iter()
                        .any(|c| matches!(c.left.as_ref().or(c.right.as_ref()), Some(a) if ["XML", "JSON", "YAML"].contains(&a.vr.as_str())));
                    if row.children.is_empty() || embedded {
                        if l.vr != r.vr || l.value != r.value || l.vm != r.vm {
                            let vr = if l.vr != r.vr {
                                format!(" [{} → {}]", l.vr, r.vr)
                            } else {
                                String::new()
                            };
                            out.push(format!(
                                "~ {here}: {} → {}{vr}",
                                short(&l.value),
                                short(&r.value)
                            ));
                        }
                    } else {
                        walk(&row.children, &here, out);
                    }
                }
                (None, None) => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&merge_nodes(before, after), "", &mut out);
    out
}

fn aggregate_children_status(children: &[DiffRow]) -> FieldStatus {
    let mut has_expected = false;
    for child in children {
        let child_statuses = [
            child.name_status,
            child.vr_status,
            child.vm_status,
            child.value_status,
        ];
        for status in child_statuses {
            match status {
                FieldStatus::Different | FieldStatus::Missing => return FieldStatus::Different,
                FieldStatus::ExpectedDifferent => has_expected = true,
                FieldStatus::Same => {}
            }
        }
    }
    if has_expected {
        FieldStatus::ExpectedDifferent
    } else {
        FieldStatus::Same
    }
}

fn node_key(node: &AttrNode) -> NodeMatchKey {
    match &node.value {
        NodeValue::SequenceItem { index } => NodeMatchKey::SequenceItem(*index),
        NodeValue::Embedded { .. } => NodeMatchKey::Embedded(hash_str(&node.keyword)),
        _ => NodeMatchKey::Tag(node.tag),
    }
}

fn attr_value_from_node(node: &AttrNode) -> AttrValue {
    let (vr, vm, value) = match &node.value {
        NodeValue::Primitive {
            vr,
            multiplicity,
            display,
        } => (vr.clone(), multiplicity.to_string(), display.clone()),
        NodeValue::Sequence {
            item_count,
            display,
        } => (
            "SQ".to_owned(),
            "1".to_owned(),
            if display.is_empty() {
                format!("<Sequence: {item_count}>")
            } else {
                display.clone()
            },
        ),
        NodeValue::SequenceItem { index } => (
            "SQ".to_owned(),
            "1".to_owned(),
            format!("<Sequence item {}>", index + 1),
        ),
        NodeValue::Other { vr } => (vr.clone(), "-".to_owned(), "<Binary value>".to_owned()),
        NodeValue::Embedded { format, value } => {
            (format.label().to_owned(), "-".to_owned(), value.clone())
        }
    };

    AttrValue {
        name: node.keyword.clone(),
        vr,
        vm,
        value,
    }
}

fn is_expected_difference(tag: Tag) -> bool {
    matches!(
        (tag.group(), tag.element()),
        (0x0008, 0x0018) | (0x0002, 0x0003)
    )
}
