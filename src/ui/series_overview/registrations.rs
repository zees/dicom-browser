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

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use crate::dicomhelper::datetime::format_dicom_datetime;
use crate::model::{
    ParsedRegistration, RegKind, RegLink, RegTree, SeriesOverviewState, SeriesPreviewRow,
    build_forest,
};
use crate::ui::tree_view::wire_row_menu;

use super::{
    CardSink, SeriesOverviewAction, description_line, head_line, show_grid, show_list_row,
};

/// Horizontal step per tree level — room for a chip on the connector.
const INDENT: f32 = 64.0;
/// Where a parent's connector stem runs, from the parent row's left edge.
const STEM_X: f32 = 12.0;
const CHIP_W: f32 = 44.0;
const CHIP_H: f32 = 16.0;

pub(super) fn show_registration_view(
    ui: &mut Ui,
    state: &SeriesOverviewState,
    shown: &[usize],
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
    for tree in &groups {
        show_tree(ui, tree, &rows, sink);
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

fn show_tree(
    ui: &mut Ui,
    tree: &RegTree,
    rows: &HashMap<&str, &SeriesPreviewRow>,
    sink: &mut CardSink<'_>,
) {
    // Rects by node position, so a child can reach its parent's.
    let mut rects: Vec<Rect> = Vec::with_capacity(tree.nodes.len());
    for node in &tree.nodes {
        let indent = node.depth as f32 * INDENT;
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
        ui.add_space(2.0);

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
            reg_chip(
                ui,
                chip,
                ("reg_tree_chip", &node.series_uid),
                &node.to_parent,
                arrow,
                rows,
                sink,
            );
        }

        // Links that close a circle, named in words under the row rather than
        // drawn as a line across the tree.
        for (other, links) in &node.cross {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.add_space(indent + 8.0);
                ui.label(RichText::new("↺ also").small().weak());
                let (_, chip) = ui.allocate_space(Vec2::new(CHIP_W, CHIP_H));
                let arrow = match flow(links, &node.series_uid) {
                    Flow::Toward => "→",
                    Flow::Away => "←",
                    Flow::Both => "↔",
                };
                reg_chip(
                    ui,
                    chip,
                    ("reg_cross_chip", &node.series_uid, other),
                    links,
                    arrow,
                    rows,
                    sink,
                );
                ui.label(RichText::new(series_title(rows, other)).small());
            });
            ui.add_space(2.0);
        }
    }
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

/// The chip on a link: kind (or count) plus direction, the registrations in
/// its tooltip, and a menu to open each one.
fn reg_chip(
    ui: &mut Ui,
    rect: Rect,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    links: &[RegLink],
    arrow: &str,
    rows: &HashMap<&str, &SeriesPreviewRow>,
    sink: &mut CardSink<'_>,
) {
    let resp = ui.interact(rect, ui.scope_id().with(id_salt), Sense::click());
    let v = ui.visuals();
    let (fill, stroke) = if resp.hovered() {
        (v.widgets.hovered.weak_bg_fill, v.widgets.hovered.bg_stroke)
    } else {
        (v.extreme_bg_color, Stroke::new(1.0, v.selection.bg_fill))
    };
    let text_color = v.strong_text_color();

    let regs = distinct_regs(links);
    let label = match regs.len() {
        0 | 1 if all_deformable(links) => format!("DEF {arrow}"),
        0 | 1 => format!("REG {arrow}"),
        n => format!("{n}× {arrow}"),
    };
    ui.painter().rect_filled(rect, CHIP_H / 2.0, fill);
    ui.painter()
        .rect_stroke(rect, CHIP_H / 2.0, stroke, egui::StrokeKind::Inside);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.5),
        text_color,
    );

    let resp = resp.on_hover_ui(|ui| {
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
                    study_uid: reg.study_uid.clone(),
                    series_uid: reg.series_uid.clone(),
                    sop_uid: reg.sop_uid.clone(),
                    sop_class_uid: reg.sop_class_uid.clone(),
                });
            }
        }
    });
}

/// Which way an edge's registrations run, seen from one end.
#[derive(Debug, PartialEq, Eq)]
enum Flow {
    /// This end is registered onto the other.
    Toward,
    /// The other end is registered onto this one.
    Away,
    /// Registrations run both ways.
    Both,
}

fn flow(links: &[RegLink], this: &str) -> Flow {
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
fn all_deformable(links: &[RegLink]) -> bool {
    !links.is_empty() && links.iter().all(|l| l.reg.kind == RegKind::Deformable)
}

/// The registrations behind some links, once each, in link order.
fn distinct_regs(links: &[RegLink]) -> Vec<&Arc<ParsedRegistration>> {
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

fn series_title(rows: &HashMap<&str, &SeriesPreviewRow>, uid: &str) -> String {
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

    #[test]
    fn a_registration_title_drops_missing_parts() {
        let l = link("r1", "a", "b", RegKind::Rigid);
        assert_eq!(reg_title(&l.reg), "Rigid registration");
    }
}
