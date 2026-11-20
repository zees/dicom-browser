//! The Series Overview's registration view (plan-44): series joined by
//! Spatial Registrations, drawn as an indented tree per connected group with
//! the group's newest series at the root.
//!
//! The layout is `model::build_forest`; this module only paints it. Nodes are
//! the rows the ☰ list draws, so a node's click, double-click and ⋮ menu are
//! exactly a list row's. Each link carries a chip naming the kind of
//! registration and which way it runs — the arrow points from the moving
//! series to the fixed one — and clicking the chip opens the REG itself.
//!
//! User-facing text names the sides as IHE-RO does: MMRO-III (rigid) says
//! *secondary → primary* image set, DRRO (deformable) *source → registered*
//! image. The code keeps the neutral `moving`/`fixed`.
//!
//! Each link also states how far apart in time its two series lie ("same
//! day", "4 mo"). DICOM has no attribute for what a registration *means* — a
//! same-session fusion and a follow-up alignment carry the same matrix — and
//! the distance between the image sets is the one observable hint. The view
//! prints it and leaves the reading to the user.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use egui::{Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::model::timeline::{days_apart, format_days_apart};
use crate::model::{
    ParsedRegistration, RegKind, RegLink, RegTree, SeriesOverviewState, SeriesPreviewRow,
    build_forest,
};
use crate::ui::overview_common::LIST_ROW_H;
use crate::ui::tree_view::wire_row_menu;

use super::{
    CardSink, SeriesOverviewAction, description_line, head_line, show_grid, show_list_row,
};

/// Horizontal step per tree level — room for a chip on the connector.
const INDENT: f32 = 64.0;
/// Where a parent's connector stem runs, from the parent row's left edge.
const STEM_X: f32 = 12.0;
const CHIP_W: f32 = 44.0;
pub(super) const CHIP_H: f32 = 16.0;
/// Height of a "↺ also" line under a row. Fixed, so `tree_height` can tell a
/// tree's height before it is drawn.
const CROSS_H: f32 = 18.0;
/// Vertical gap after each row and each "↺ also" line.
const ROW_GAP: f32 = 2.0;

/// Series the view outlines (jumped to from the timeline), and whether to
/// scroll to the first of them this frame.
pub(super) struct RegHighlight<'a> {
    pub uids: &'a [String],
    pub scroll: bool,
}

pub(super) fn show_registration_view(
    ui: &mut Ui,
    state: &SeriesOverviewState,
    shown: &[usize],
    highlight: RegHighlight<'_>,
    sink: &mut CardSink<'_>,
) {
    // `rows` is kept newest first, which is the order roots and children take.
    let order: Vec<&str> = state
        .rows
        .iter()
        .map(|r| r.series_instance_uid.as_str())
        .collect();
    let forest = build_forest(&state.registrations.links, &order);
    let rows: HashMap<&str, &SeriesPreviewRow> = state
        .rows
        .iter()
        .map(|r| (r.series_instance_uid.as_str(), r))
        .collect();
    let shown_uids: HashSet<&str> = shown
        .iter()
        .map(|&i| state.rows[i].series_instance_uid.as_str())
        .collect();
    let in_forest: HashSet<&str> = forest
        .iter()
        .flat_map(|t| t.nodes.iter())
        .map(|n| n.series_uid.as_str())
        .collect();

    // A group is drawn whole once any member passes the filter: leaving the
    // others out would cut a chain in two and hide how the rest connect.
    let groups: Vec<&RegTree> = forest
        .iter()
        .filter(|t| {
            t.nodes
                .iter()
                .any(|n| shown_uids.contains(n.series_uid.as_str()))
        })
        .collect();

    if groups.is_empty() {
        let msg = if state.registrations.scanning {
            "Reading registrations…"
        } else if forest.is_empty() {
            "No registration links two of these series."
        } else {
            "No registered series match the filter."
        };
        ui.add_space(4.0);
        ui.label(RichText::new(msg).italics().color(Color32::GRAY));
        ui.add_space(8.0);
    }
    let mut scroll = highlight.scroll;
    for tree in &groups {
        show_tree(ui, tree, &rows, highlight.uids, &mut scroll, 0.0, sink);
        ui.add_space(12.0);
    }

    let rest: Vec<usize> = shown
        .iter()
        .copied()
        .filter(|&i| !in_forest.contains(state.rows[i].series_instance_uid.as_str()))
        .collect();
    if !rest.is_empty() {
        ui.label(RichText::new("Not registered").strong());
        ui.add_space(4.0);
        show_grid(ui, state, &rest, sink);
    }
}

/// What `show_tree` takes vertically in a Ui with `item_spacing.y == 0` (the
/// timeline's entries, whose heights are laid out before drawing).
pub(super) fn tree_height(tree: &RegTree) -> f32 {
    tree.nodes
        .iter()
        .map(|n| LIST_ROW_H + ROW_GAP + n.cross.len() as f32 * (CROSS_H + ROW_GAP))
        .sum()
}

/// One group as an indented tree. `base_indent` shifts the whole tree right
/// (the timeline sets it off from the study's own series list).
pub(super) fn show_tree(
    ui: &mut Ui,
    tree: &RegTree,
    rows: &HashMap<&str, &SeriesPreviewRow>,
    highlight: &[String],
    scroll: &mut bool,
    base_indent: f32,
    sink: &mut CardSink<'_>,
) {
    // Rects by node position, so a child can reach its parent's.
    let mut rects: Vec<Rect> = Vec::with_capacity(tree.nodes.len());
    for node in &tree.nodes {
        let indent = base_indent + node.depth as f32 * INDENT;
        let rect = match rows.get(node.series_uid.as_str()) {
            Some(row) => {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(indent);
                    show_list_row(ui, row, sink)
                })
                .inner
            }
            // Not reachable: the forest is built from these very rows.
            None => Rect::NOTHING,
        };
        rects.push(rect);
        ui.add_space(ROW_GAP);

        if rect.is_positive() && highlight.contains(&node.series_uid) {
            // The outline a selected marker wears in the timeline.
            ui.painter().rect_stroke(
                rect,
                4.0,
                Stroke::new(2.0, ui.visuals().selection.bg_fill),
                egui::StrokeKind::Inside,
            );
            if std::mem::take(scroll) {
                ui.scroll_to_rect(rect, Some(Align::Center));
            }
        }

        if let Some(p) = node.parent
            && rects[p].is_positive()
            && rect.is_positive()
        {
            let parent = rects[p];
            paint_connector(ui, parent, rect, all_deformable(&node.to_parent));
            let stub_mid = (parent.left() + STEM_X + rect.left()) / 2.0 + 2.0;
            let chip = Rect::from_center_size(
                Pos2::new(stub_mid, rect.center().y),
                Vec2::new(CHIP_W, CHIP_H),
            );
            // The parent row is above: ↑ means this series was registered onto it.
            let arrow = match flow(&node.to_parent, &node.series_uid) {
                Flow::Toward => "↑",
                Flow::Away => "↓",
                Flow::Both => "↕",
            };
            let parent_uid = tree.nodes[p].series_uid.as_str();
            let apart = gap_between(rows, &node.series_uid, parent_uid);
            reg_chip(
                ui,
                chip,
                ("reg_tree_chip", &node.series_uid),
                &node.to_parent,
                arrow,
                apart.as_deref(),
                rows,
                sink,
            );
            // How far apart in time the two series lie, under the chip — the
            // row is tall enough to carry it on the connector's stub.
            if let Some(apart) = apart {
                ui.painter().text(
                    Pos2::new(stub_mid, chip.bottom() + 2.0),
                    Align2::CENTER_TOP,
                    apart,
                    FontId::proportional(10.0),
                    ui.visuals().weak_text_color(),
                );
            }
        }

        // Links that close a circle, named in words under the row rather than
        // drawn as a line across the tree.
        for (other, links) in &node.cross {
            let size = Vec2::new(ui.available_width(), CROSS_H);
            ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_height(CROSS_H);
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add_space(indent + 8.0);
                ui.label(RichText::new("↺ also").small().weak());
                let (_, chip) = ui.allocate_space(Vec2::new(CHIP_W, CHIP_H));
                let arrow = match flow(links, &node.series_uid) {
                    Flow::Toward => "→",
                    Flow::Away => "←",
                    Flow::Both => "↔",
                };
                let apart = gap_between(rows, &node.series_uid, other);
                reg_chip(
                    ui,
                    chip,
                    ("reg_cross_chip", &node.series_uid, other),
                    links,
                    arrow,
                    apart.as_deref(),
                    rows,
                    sink,
                );
                ui.label(RichText::new(series_title(rows, other)).small());
                if let Some(apart) = apart {
                    ui.label(RichText::new(format!("· {apart}")).small().weak());
                }
            });
            ui.add_space(ROW_GAP);
        }
    }
}

/// The distance in time between two series, in words; `None` when either
/// is undated or unknown.
pub(super) fn gap_between(
    rows: &HashMap<&str, &SeriesPreviewRow>,
    a: &str,
    b: &str,
) -> Option<String> {
    let (a, b) = (rows.get(a)?, rows.get(b)?);
    days_apart(a.sort_key(), b.sort_key()).map(format_days_apart)
}

/// The elbow from a parent's stem to a child row. Dashed for a deformable
/// registration.
fn paint_connector(ui: &Ui, parent: Rect, child: Rect, dashed: bool) {
    let stroke = Stroke::new(1.5, ui.visuals().selection.bg_fill);
    let x = parent.left() + STEM_X;
    let y = child.center().y;
    let points = [
        Pos2::new(x, parent.bottom()),
        Pos2::new(x, y),
        Pos2::new(child.left(), y),
    ];
    if dashed {
        ui.painter()
            .extend(egui::Shape::dashed_line(&points, stroke, 5.0, 3.0));
    } else {
        ui.painter().add(egui::Shape::line(points.to_vec(), stroke));
    }
}

/// A pill-shaped chip with a short label — the registration chips here and the
/// timeline's 🔗 chip. The caller has already registered `resp` on `rect`.
pub(super) fn paint_chip(ui: &Ui, rect: Rect, label: &str, hovered: bool) {
    let v = ui.visuals();
    let (fill, stroke) = if hovered {
        (v.widgets.hovered.weak_bg_fill, v.widgets.hovered.bg_stroke)
    } else {
        (v.extreme_bg_color, Stroke::new(1.0, v.selection.bg_fill))
    };
    ui.painter().rect_filled(rect, CHIP_H / 2.0, fill);
    ui.painter()
        .rect_stroke(rect, CHIP_H / 2.0, stroke, egui::StrokeKind::Inside);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.5),
        v.strong_text_color(),
    );
}

/// The chip on a link: kind (or count) plus direction, the registrations in
/// its tooltip, and a menu to open each one. `apart` is the distance in time
/// between the link's two series, when both are dated.
#[allow(clippy::too_many_arguments)]
fn reg_chip(
    ui: &mut Ui,
    rect: Rect,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    links: &[RegLink],
    arrow: &str,
    apart: Option<&str>,
    rows: &HashMap<&str, &SeriesPreviewRow>,
    sink: &mut CardSink<'_>,
) {
    let resp = ui.interact(rect, ui.scope_id().with(id_salt), Sense::click());
    let regs = distinct_regs(links);
    let label = match regs.len() {
        0 | 1 if all_deformable(links) => format!("DEF {arrow}"),
        0 | 1 => format!("REG {arrow}"),
        n => format!("{n}× {arrow}"),
    };
    paint_chip(ui, rect, &label, resp.hovered());

    let resp = resp.on_hover_ui(|ui| {
        if let Some(apart) = apart {
            ui.label(apart_sentence(apart));
        }
        for (i, reg) in regs.iter().enumerate() {
            if i > 0 {
                ui.separator();
            }
            ui.label(RichText::new(reg_title(reg)).strong());
            let mine = || links.iter().filter(|l| l.reg.sop_uid == reg.sop_uid);
            let (moving_name, fixed_name) = side_names(reg.kind);
            for l in mine() {
                ui.label(format!(
                    "{moving_name}: {}  →  {fixed_name}: {}",
                    series_title(rows, &l.moving),
                    series_title(rows, &l.fixed)
                ));
            }
            if mine().any(|l| l.via_frame) {
                ui.label(
                    RichText::new(
                        "Matched by Frame of Reference: the registration names no images \
                         for one side",
                    )
                    .small()
                    .weak(),
                );
            }
        }
        let mut kinds: Vec<RegKind> = Vec::new();
        for reg in &regs {
            if !kinds.contains(&reg.kind) {
                kinds.push(reg.kind);
            }
        }
        let arrows: Vec<String> = kinds
            .into_iter()
            .map(|k| {
                let (moving_name, fixed_name) = side_names(k);
                format!("{moving_name} → {fixed_name}")
            })
            .collect();
        ui.label(
            RichText::new(format!("Arrow: {} · click to open", arrows.join(" / ")))
                .small()
                .weak(),
        );
    });

    let pi = sink.pi;
    let actions = &mut *sink.actions;
    wire_row_menu(&resp, &resp, |ui| {
        for reg in &regs {
            let open = ui
                .add_enabled(
                    pi.is_some(),
                    egui::Button::new(format!("Open {}", reg_title(reg))),
                )
                .on_disabled_hover_text("This patient is not in the browser tree");
            if open.clicked()
                && let Some(pi) = pi
            {
                actions.push(SeriesOverviewAction::OpenRegistration {
                    pi,
                    reg: crate::backend::InstanceRef::new(
                        &reg.study_uid,
                        &reg.series_uid,
                        &reg.sop_uid,
                        &reg.sop_class_uid,
                    ),
                });
            }
        }
    });
}

/// "Series dated the same day" / "Series dates 4 mo apart".
fn apart_sentence(apart: &str) -> String {
    if apart == "same day" {
        "Series dated the same day".to_owned()
    } else {
        format!("Series dates {apart} apart")
    }
}

/// Which way an edge's registrations run, seen from one end.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Flow {
    /// This end is registered onto the other.
    Toward,
    /// The other end is registered onto this one.
    Away,
    /// Registrations run both ways.
    Both,
}

pub(super) fn flow(links: &[RegLink], this: &str) -> Flow {
    let toward = links.iter().any(|l| l.moving == this);
    let away = links.iter().any(|l| l.fixed == this);
    match (toward, away) {
        (true, false) => Flow::Toward,
        (false, true) => Flow::Away,
        _ => Flow::Both,
    }
}

/// `(moving, fixed)` side names as IHE-RO words them: MMRO-III for rigid
/// registrations, DRRO for deformable ones.
fn side_names(kind: RegKind) -> (&'static str, &'static str) {
    match kind {
        RegKind::Rigid => ("Secondary", "Primary"),
        RegKind::Deformable => ("Source", "Registered"),
    }
}

/// Deformable only when every registration of the edge is; a mixed edge is
/// drawn as a rigid one.
pub(super) fn all_deformable(links: &[RegLink]) -> bool {
    !links.is_empty() && links.iter().all(|l| l.reg.kind == RegKind::Deformable)
}

/// The registrations behind some links, once each, in link order.
pub(super) fn distinct_regs(links: &[RegLink]) -> Vec<&Arc<ParsedRegistration>> {
    let mut out: Vec<&Arc<ParsedRegistration>> = Vec::new();
    for l in links {
        if !out.iter().any(|r| r.sop_uid == l.reg.sop_uid) {
            out.push(&l.reg);
        }
    }
    out
}

/// "Rigid registration · CT_MR · 12.03.2026 08:14", dropping missing parts.
fn reg_title(reg: &ParsedRegistration) -> String {
    let mut title = format!("{} registration", reg.kind.label());
    if !reg.label.is_empty() {
        title.push_str(" · ");
        title.push_str(&reg.label);
    }
    let date = format_dicom_datetime(&reg.date, &reg.time);
    if !date.is_empty() {
        title.push_str(" · ");
        title.push_str(&date);
    }
    title
}

pub(super) fn series_title(rows: &HashMap<&str, &SeriesPreviewRow>, uid: &str) -> String {
    let Some(row) = rows.get(uid) else {
        return uid.to_owned();
    };
    let date = format_dicom_datetime(&row.series_date, &row.series_time);
    if date.is_empty() {
        format!("{} · {}", head_line(row), description_line(row))
    } else {
        format!("{} · {} · {date}", head_line(row), description_line(row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RegSide;
    use crate::model::registration_graph::RegTreeNode;

    fn link(sop: &str, moving: &str, fixed: &str, kind: RegKind) -> RegLink {
        RegLink {
            moving: moving.to_owned(),
            fixed: fixed.to_owned(),
            reg: Arc::new(ParsedRegistration {
                study_uid: String::new(),
                series_uid: String::new(),
                sop_uid: sop.to_owned(),
                sop_class_uid: String::new(),
                kind,
                label: String::new(),
                date: String::new(),
                time: String::new(),
                fixed: RegSide::default(),
                moving: RegSide::default(),
            }),
            via_frame: false,
        }
    }

    #[test]
    fn flow_is_read_from_the_named_end() {
        let links = [link("r1", "a", "b", RegKind::Rigid)];
        assert_eq!(flow(&links, "a"), Flow::Toward);
        assert_eq!(flow(&links, "b"), Flow::Away);
        let both = [
            link("r1", "a", "b", RegKind::Rigid),
            link("r2", "b", "a", RegKind::Rigid),
        ];
        assert_eq!(flow(&both, "a"), Flow::Both);
    }

    #[test]
    fn a_mixed_edge_is_not_drawn_as_deformable() {
        let links = [
            link("r1", "a", "b", RegKind::Deformable),
            link("r2", "a", "b", RegKind::Rigid),
        ];
        assert!(!all_deformable(&links));
        assert!(all_deformable(&links[..1]));
        assert_eq!(distinct_regs(&links).len(), 2);
    }

    fn tree(uids: &[&str], cross_on_last: usize) -> RegTree {
        let n = uids.len();
        RegTree {
            nodes: uids
                .iter()
                .enumerate()
                .map(|(i, u)| RegTreeNode {
                    series_uid: (*u).to_owned(),
                    depth: usize::from(i > 0),
                    parent: (i > 0).then_some(0),
                    to_parent: Vec::new(),
                    cross: if i + 1 == n {
                        (0..cross_on_last)
                            .map(|k| (format!("x{k}"), Vec::new()))
                            .collect()
                    } else {
                        Vec::new()
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn tree_height_counts_rows_and_cross_lines() {
        let row = LIST_ROW_H + ROW_GAP;
        assert_eq!(tree_height(&tree(&["a", "b", "c"], 0)), 3.0 * row);
        assert_eq!(
            tree_height(&tree(&["a", "b"], 2)),
            2.0 * row + 2.0 * (CROSS_H + ROW_GAP)
        );
    }

    #[test]
    fn a_registration_title_drops_missing_parts() {
        let l = link("r1", "a", "b", RegKind::Rigid);
        assert_eq!(reg_title(&l.reg), "Rigid registration");
    }
}
