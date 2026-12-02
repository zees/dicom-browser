use crate::dicomhelper::dicom_edit::AttrPath;
use crate::dicomhelper::dicom_file::{AttrNode, NodeValue};
use dicom_core::Tag;
use dicom_dictionary_std::tags;
use egui::{Color32, RichText};

pub(super) const VALUE_PREVIEW_MAX_CHARS: usize = 100;

pub(super) fn truncate_preview(value: &str, max_chars: usize) -> String {
    let mut iter = value.chars();
    let preview: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

/// Attaches a PS3.5 Table 6.2-1 tooltip (definition, character repertoire,
/// length of value) to `resp` for every VR code in `vr` (e.g. `"DS"`,
/// `"US or SS"`). Text that names no VR (`"—"`, embedded formats) gets none.
pub(super) fn vr_hover(resp: egui::Response, vr: &str) -> egui::Response {
    use crate::dicomhelper::vr_definitions::vr_definitions_in;
    let defs = vr_definitions_in(vr);
    if defs.is_empty() {
        return resp;
    }
    resp.on_hover_ui(|ui| {
        ui.set_max_width(480.0);
        for (i, d) in defs.iter().enumerate() {
            if i > 0 {
                ui.separator();
            }
            ui.label(RichText::new(format!("{} – {}", d.code, d.name)).strong());
            ui.add_space(4.0);
            for (heading, text) in [
                ("Definition", d.definition),
                ("Character Repertoire", d.character_repertoire),
                ("Length of Value", d.length_of_value),
            ] {
                ui.label(RichText::new(heading).strong().small());
                ui.label(text);
                ui.add_space(4.0);
            }
        }
        ui.label(RichText::new("DICOM PS3.5 Table 6.2-1").small().weak());
    })
}

pub(super) fn collect_visible_rows(nodes: &[AttrNode], depth: usize) -> Vec<(&AttrNode, usize)> {
    let mut rows = Vec::new();
    for node in nodes {
        rows.push((node, depth));
        if node.expanded && !node.children.is_empty() {
            rows.extend(collect_visible_rows(&node.children, depth + 1));
        }
    }
    rows
}

/// Primitive attributes of every sequence item enclosing visible row
/// `row_idx`, innermost item first (the shape of `RenderContext`).  Ancestors
/// are found by walking back to rows of smaller depth; an item's collapsed
/// children are still in `children`.  The row's own node is left out.
pub(super) fn enclosing_item_attrs(
    rows: &[(&AttrNode, usize)],
    row_idx: usize,
) -> Vec<Vec<(Tag, String)>> {
    let Some(&(target, mut depth)) = rows.get(row_idx) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for &(node, d) in rows[..row_idx].iter().rev() {
        if depth == 0 {
            break;
        }
        if d >= depth {
            continue;
        }
        depth = d;
        if matches!(node.value, NodeValue::SequenceItem { .. }) {
            items.push(
                node.children
                    .iter()
                    .filter(|c| !std::ptr::eq(*c, target))
                    .filter_map(|c| match &c.value {
                        NodeValue::Primitive { display, .. } => Some((c.tag, display.clone())),
                        _ => None,
                    })
                    .collect(),
            );
        }
    }
    items
}

pub(super) fn collect_all_rows(nodes: &[AttrNode], depth: usize) -> Vec<(&AttrNode, usize)> {
    let mut rows = Vec::new();
    for node in nodes {
        rows.push((node, depth));
        if !node.children.is_empty() {
            rows.extend(collect_all_rows(&node.children, depth + 1));
        }
    }
    rows
}

pub(super) fn toggle_expanded_by_visible_row(nodes: &mut Vec<AttrNode>, target_row: usize) {
    fn visit(nodes: &mut [AttrNode], target_row: usize, idx: &mut usize) -> bool {
        for node in nodes {
            let this_row = *idx;
            *idx += 1;
            if this_row == target_row {
                if !node.children.is_empty() {
                    node.expanded = !node.expanded;
                }
                return true;
            }
            if node.expanded
                && !node.children.is_empty()
                && visit(&mut node.children, target_row, idx)
            {
                return true;
            }
        }
        false
    }
    let mut idx = 0usize;
    let _ = visit(nodes.as_mut_slice(), target_row, &mut idx);
}

/// Walk the tree and expand all ancestors of the node at `target_flat_idx`.
pub(super) fn expand_path_to_flat_idx(
    nodes: &mut [AttrNode],
    target: usize,
    idx: &mut usize,
) -> bool {
    for node in nodes.iter_mut() {
        let this = *idx;
        *idx += 1;
        if this == target {
            return true;
        }
        if !node.children.is_empty() && expand_path_to_flat_idx(&mut node.children, target, idx) {
            node.expanded = true;
            return true;
        }
    }
    false
}

/// Expand every sequence and item above the row at `path`; whether that row
/// exists. Decoded-document rows share their attribute's path and are never
/// the target.
pub(super) fn expand_to_path(nodes: &mut [AttrNode], path: &AttrPath) -> bool {
    for node in nodes.iter_mut() {
        if matches!(node.value, NodeValue::Embedded { .. }) {
            continue;
        }
        if node.path == *path {
            return true;
        }
        if !node.children.is_empty()
            && is_ancestor(&node.path, path)
            && expand_to_path(&mut node.children, path)
        {
            node.expanded = true;
            return true;
        }
    }
    false
}

/// Whether the row at `a` (a sequence or an item) holds the row at `p`.
fn is_ancestor(a: &AttrPath, p: &AttrPath) -> bool {
    let n = a.items.len();
    if p.items.len() < n || p.items[..n] != a.items[..] {
        return false;
    }
    match a.leaf {
        // A sequence: `p` runs through one of its items.
        Some(seq) => p.items.get(n).is_some_and(|(s, _)| *s == seq),
        // An item: `p` is inside it.
        None => p != a,
    }
}

pub(super) fn vis_row_for_flat_idx(nodes: &[AttrNode], flat_target: usize) -> Option<usize> {
    let mut flat = 0usize;
    let mut vis = 0usize;
    vis_row_inner(nodes, flat_target, &mut flat, &mut vis)
}

fn vis_row_inner(
    nodes: &[AttrNode],
    flat_target: usize,
    flat: &mut usize,
    vis: &mut usize,
) -> Option<usize> {
    for node in nodes {
        let this_flat = *flat;
        *flat += 1;
        *vis += 1;
        if this_flat == flat_target {
            return Some(*vis - 1);
        }
        if !node.children.is_empty() {
            if node.expanded {
                if let Some(r) = vis_row_inner(&node.children, flat_target, flat, vis) {
                    return Some(r);
                }
            } else {
                count_all_flat(&node.children, flat);
            }
        }
    }
    None
}

fn count_all_flat(nodes: &[AttrNode], counter: &mut usize) {
    for node in nodes {
        *counter += 1;
        if !node.children.is_empty() {
            count_all_flat(&node.children, counter);
        }
    }
}

/// Extract the display value of a Primitive node with the given (group, element).
pub(super) fn prim_val(nodes: &[AttrNode], group: u16, element: u16) -> Option<String> {
    let tag = dicom_core::Tag(group, element);
    nodes.iter().find_map(|n| {
        if n.tag == tag
            && let NodeValue::Primitive { display, .. } = &n.value
        {
            return Some(display.clone());
        }
        None
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn row_context_menu(
    ui: &mut egui::Ui,
    tag_str: &str,
    keyword: &str,
    vm_str: &str,
    vr_str: &str,
    val_str: &str,
    val_for_search: Option<&str>,
    instance_sop_class_uid: Option<&str>,
    rows: &[(&AttrNode, usize)],
    row_idx: usize,
) {
    ui.add_enabled_ui(val_for_search.is_some(), |ui| {
        if ui.button("Copy Value").clicked() {
            ui.ctx().copy_text(val_for_search.unwrap_or("").to_owned());
            ui.close();
        }
    });

    ui.menu_button("Copy Special", |ui| {
        if ui.button("Entire Attribute").clicked() {
            ui.ctx().copy_text(format!(
                "{}\t{}\t{}\t{}\t{}",
                tag_str, keyword, vm_str, vr_str, val_str
            ));
            ui.close();
        }
        if ui.button("Attribute Tag").clicked() {
            ui.ctx().copy_text(tag_str.to_owned());
            ui.close();
        }
        if ui.button("Sequence Tag Path").clicked() {
            ui.ctx().copy_text(compute_sequence_tag_path(rows, row_idx));
            ui.close();
        }
    });

    ui.separator();

    if let Some(uid) = instance_sop_class_uid {
        let url =
            crate::dicomhelper::sop_class_lookup::sop_class_part3_url(uid).unwrap_or_else(|| {
                "https://dicom.nema.org/medical/dicom/current/output/chtml/part06/chapter_a.html"
                    .to_owned()
            });
        if ui.button("Lookup SOP Class").clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            ui.close();
        }
        ui.separator();
    }

    ui.menu_button("Search", |ui| {
        if ui.button("Search Standard for Attribute").clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(format!(
                "https://dicom.nema.org/search/?q=%22{}%22",
                tag_str
            )));
            ui.close();
        }
        ui.add_enabled_ui(val_for_search.is_some(), |ui| {
            if ui.button("Search Standard for Value").clicked() {
                if let Some(val) = val_for_search {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(format!(
                        "https://dicom.nema.org/search/?q=%22{}%22",
                        val
                    )));
                }
                ui.close();
            }
        });
    });
}

fn compute_sequence_tag_path(rows: &[(&AttrNode, usize)], target_row: usize) -> String {
    let (target_node, target_depth) = rows[target_row];

    let mut path: Vec<String> = Vec::new();
    if !matches!(target_node.value, NodeValue::SequenceItem { .. }) {
        path.push(format!(
            "({:04X},{:04X})",
            target_node.tag.group(),
            target_node.tag.element()
        ));
    }

    let mut seek_depth = target_depth;
    for i in (0..target_row).rev() {
        let (node, depth) = rows[i];
        if depth < seek_depth {
            seek_depth = depth;
            if !matches!(node.value, NodeValue::SequenceItem { .. }) {
                path.push(format!(
                    "({:04X},{:04X})",
                    node.tag.group(),
                    node.tag.element()
                ));
            }
            if depth == 0 {
                break;
            }
        }
    }

    path.reverse();
    path.join("->")
}

/// Text colour used for cells that fall inside the selection rectangle. The
/// selection highlight (`SELECTION_BG`) blends to a bright blue, so the normal
/// light text loses contrast; a near-black colour keeps it readable.
pub(super) const SELECTED_TEXT_COLOR: Color32 = Color32::from_rgb(20, 20, 20);

/// Render a small monospace label, highlighting case-insensitive occurrences of `query` in `text`.
/// When `selected` is set the text is drawn dark so it stays readable on top of
/// the selection highlight (this still wins over `color`). Otherwise, when
/// `color` is `Some`, it is used instead of the theme text colour — used for
/// per-VR value colouring; other call sites pass `None`.
///
/// The label is not text-selectable: a selectable label senses click-and-drag
/// and would swallow clicks/double-clicks meant for the table cell beneath it
/// (the table has its own cell selection and copy). It still senses hover, so
/// tooltips attached to the returned response work.
pub(super) fn highlighted_label(
    ui: &mut egui::Ui,
    text: &str,
    query: &str,
    selected: bool,
    color: Option<Color32>,
) -> egui::Response {
    let lower = text.to_lowercase();
    let can_highlight = !query.is_empty() && lower.len() == text.len() && lower.contains(query);
    if !can_highlight {
        let mut rt = RichText::new(text).small().monospace();
        if selected {
            rt = rt.color(SELECTED_TEXT_COLOR);
        } else if let Some(c) = color {
            rt = rt.color(c);
        }
        return ui.add(egui::Label::new(rt).selectable(false));
    }

    let style = ui.style();
    let font_id = egui::TextStyle::Monospace.resolve(style);
    let text_color = if selected {
        SELECTED_TEXT_COLOR
    } else if let Some(c) = color {
        c
    } else {
        style.visuals.text_color()
    };
    let highlight_bg = if style.visuals.dark_mode {
        Color32::from_rgb(150, 120, 30)
    } else {
        Color32::from_rgb(255, 230, 100)
    };

    let normal_fmt = egui::text::TextFormat {
        font_id: font_id.clone(),
        color: text_color,
        ..Default::default()
    };
    let highlight_fmt = egui::text::TextFormat {
        font_id: font_id.clone(),
        color: Color32::BLACK,
        background: highlight_bg,
        ..Default::default()
    };

    let mut job = egui::text::LayoutJob::default();
    let mut cursor = 0;
    let qlen = query.len();
    while let Some(pos) = lower[cursor..].find(query) {
        let m_start = cursor + pos;
        let m_end = m_start + qlen;
        if m_start > cursor {
            job.append(&text[cursor..m_start], 0.0, normal_fmt.clone());
        }
        job.append(&text[m_start..m_end], 0.0, highlight_fmt.clone());
        cursor = m_end;
    }
    if cursor < text.len() {
        job.append(&text[cursor..], 0.0, normal_fmt.clone());
    }

    ui.add(egui::Label::new(job).selectable(false))
}

/// Returns `true` if any searchable text in `node` contains `query` (lower-cased).
pub(super) fn node_matches_query(node: &AttrNode, query: &str) -> bool {
    // Embedded-document nodes have no real DICOM tag, so skip the tag match.
    if !matches!(node.value, NodeValue::Embedded { .. }) {
        let tag_str = format!("({:04x},{:04x})", node.tag.group(), node.tag.element());
        if tag_str.contains(query) {
            return true;
        }
    }
    if node.keyword.to_lowercase().contains(query) {
        return true;
    }
    match &node.value {
        NodeValue::Primitive { vr, display, .. } => {
            if vr.to_lowercase().contains(query) {
                return true;
            }
            if display.to_lowercase().contains(query) {
                return true;
            }
            if vr == "UI"
                && let Some(name) = crate::config::resolve_uid_manufacturer(display)
                && name.to_lowercase().contains(query)
            {
                return true;
            }
            if node.tag == tags::SPECIFIC_CHARACTER_SET
                && display
                    .split('\\')
                    .filter_map(crate::dicomhelper::character_set::resolve_character_set_name)
                    .any(|name| name.to_lowercase().contains(query))
            {
                return true;
            }
        }
        NodeValue::Sequence { .. } => {}
        NodeValue::SequenceItem { index } => {
            if format!("item {}", index + 1).contains(query) {
                return true;
            }
        }
        NodeValue::Other { vr } => {
            if vr.to_lowercase().contains(query) {
                return true;
            }
        }
        NodeValue::Embedded { format, value } => {
            if format.label().to_lowercase().contains(query) {
                return true;
            }
            if value.to_lowercase().contains(query) {
                return true;
            }
        }
    }
    false
}

/// Build a TSV string for the selected rectangle of the attribute table.
/// Row 0 is the header; rows 1..n map to `rows[row-1]`.
pub(super) fn copy_attr_selection(
    rows: &[(&AttrNode, usize)],
    anchor: (usize, usize),
    cursor: (usize, usize),
) -> String {
    const HEADERS: [&str; 5] = ["Tag", "Keyword", "VM", "VR", "Value"];

    let min_r = anchor.0.min(cursor.0);
    let max_r = anchor.0.max(cursor.0);
    let min_c = anchor.1.min(cursor.1);
    let max_c = anchor.1.max(cursor.1);

    let mut out = String::new();
    for r in min_r..=max_r {
        for c in min_c..=max_c {
            if c > min_c {
                out.push('\t');
            }
            if r == 0 {
                out.push_str(HEADERS.get(c).copied().unwrap_or(""));
            } else if let Some((node, _)) = rows.get(r - 1) {
                let cell = match c {
                    0 => {
                        if matches!(node.value, NodeValue::Embedded { .. }) {
                            String::new()
                        } else {
                            format!("({:04X},{:04X})", node.tag.group(), node.tag.element())
                        }
                    }
                    1 => node.keyword.clone(),
                    2 => match &node.value {
                        NodeValue::Primitive { multiplicity, .. } => multiplicity.to_string(),
                        NodeValue::Sequence { item_count, .. } => item_count.to_string(),
                        NodeValue::SequenceItem { index } => format!("Item {}", index + 1),
                        NodeValue::Other { .. } => "—".to_owned(),
                        NodeValue::Embedded { .. } => "—".to_owned(),
                    },
                    3 => match &node.value {
                        NodeValue::Primitive { vr, .. } => vr.clone(),
                        NodeValue::Sequence { .. } | NodeValue::SequenceItem { .. } => {
                            "SQ".to_owned()
                        }
                        NodeValue::Other { vr } => vr.clone(),
                        NodeValue::Embedded { format, .. } => format.label().to_owned(),
                    },
                    4 => match &node.value {
                        NodeValue::Primitive { display, .. } => {
                            truncate_preview(display, VALUE_PREVIEW_MAX_CHARS)
                        }
                        NodeValue::Sequence { display, .. } => {
                            truncate_preview(display, VALUE_PREVIEW_MAX_CHARS)
                        }
                        NodeValue::SequenceItem { .. } => String::new(),
                        NodeValue::Other { .. } => "<binary>".to_owned(),
                        NodeValue::Embedded { value, .. } => {
                            truncate_preview(value, VALUE_PREVIEW_MAX_CHARS)
                        }
                    },
                    _ => String::new(),
                };
                out.push_str(&cell);
            }
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prim(tag: Tag, display: &str) -> AttrNode {
        AttrNode {
            tag,
            keyword: String::new(),
            value: NodeValue::Primitive {
                vr: "DS".to_owned(),
                multiplicity: 1,
                display: display.to_owned(),
            },
            children: Vec::new(),
            expanded: false,
            path: Default::default(),
        }
    }

    fn seq(tag: Tag, items: Vec<Vec<AttrNode>>) -> AttrNode {
        AttrNode {
            tag,
            keyword: String::new(),
            value: NodeValue::Sequence {
                item_count: items.len(),
                display: String::new(),
            },
            children: items
                .into_iter()
                .enumerate()
                .map(|(index, children)| AttrNode {
                    tag,
                    keyword: String::new(),
                    value: NodeValue::SequenceItem { index },
                    children,
                    expanded: true,
                    path: Default::default(),
                })
                .collect(),
            expanded: true,
            path: Default::default(),
        }
    }

    #[test]
    fn enclosing_item_attrs_reaches_roi_contour_item() {
        let color = tags::ROI_DISPLAY_COLOR;
        let geom_type = tags::CONTOUR_GEOMETRIC_TYPE;
        let data = tags::CONTOUR_DATA;
        let tree = vec![
            prim(tags::SOP_CLASS_UID, "1.2.840.10008.5.1.4.1.1.481.3"),
            seq(
                tags::ROI_CONTOUR_SEQUENCE,
                vec![vec![
                    prim(color, "255\\0\\0"),
                    seq(
                        tags::CONTOUR_SEQUENCE,
                        vec![vec![
                            prim(geom_type, "CLOSED_PLANAR"),
                            prim(data, "1\\2\\3"),
                        ]],
                    ),
                ]],
            ),
        ];
        let rows = collect_visible_rows(&tree, 0);
        let row_idx = rows.iter().position(|(n, _)| n.tag == data).unwrap();

        let items = enclosing_item_attrs(&rows, row_idx);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], vec![(geom_type, "CLOSED_PLANAR".to_owned())]);
        assert_eq!(items[1], vec![(color, "255\\0\\0".to_owned())]);

        // A top-level attribute has no enclosing item.
        assert!(enclosing_item_attrs(&rows, 0).is_empty());
    }
}
