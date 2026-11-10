//! The body of a ☰ bundle row: the bundle as a tree (plan-72).
//!
//! ```text
//! RT Dose
//!   summation · type · comment │ grid · units
//! RT Plan
//!   label (name) · date · 28 fx · 7 Tx beams
//!   Dose References (n)   → ROI links into the structure set
//!   Beams (n)
//! RT Structure Set
//!   label · n ROIs · date
//!   ROIs by type, marked with the dose references that name them
//! ```
//!
//! A dose baseline (plan-73) shows its Parametric Map doses (and how many DVH
//! cutouts it ignores), its segmentations, its image sets and a greyed line
//! for the vendor plan it does not interpret.
//!
//! Every top-level node is the object kind alone and unfolds to what the
//! bundle holds of it. The dose line comes from the sweep and is always there.
//! The plan and structure set nodes also show what is *inside* those objects,
//! which the sweep's background pass collects ([`RtBundleState::details`]);
//! until it is in, their summary line stands alone. Pure view: it reads the
//! bundle and pushes `TreeAction`s; nothing here asks for data.
//!
//! Every node id is built from the bundle's key and the object's SOP UID, never
//! from a position, so what is unfolded survives a rescan that reorders the
//! bundles.
//!
//! [`RtBundleState::details`]: crate::model::RtBundleState::details

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Color32, Id, RichText, Ui};

use crate::model::rt_bundle_detail::{
    beam_for_dose, energy_text, gantry_text, plan_line, refs_by_roi, roi_for, rois_display_order,
};
use crate::model::{
    BaselineInfo, BeamSummary, DoseEncoding, DoseRefSummary, PlanDoseTopology, RoiGroup, RoiLink,
    RoiSummary, RtBundle, RtDoseInfo, RtImageLocations, RtObjectDetail, RtPlanDetail, RtPlanInfo,
    RtStructDetail, RtStructInfo, classify_plan_doses,
};
use crate::ui::overview_common::ACCENT;
use crate::ui::tree_view::TreeAction;

use super::{GRAY, Pending, initial_dose_selection, open_attributes};

/// Above this many ROIs the Structures branch groups them by type, so a
/// 120-ROI head-and-neck set stays navigable.
const GROUP_ROIS_ABOVE: usize = 30;

/// How long an ROI reached through a dose reference stays highlighted.
const FOCUS_SECS: f64 = 1.5;

const WARN: Color32 = Color32::from_rgb(190, 130, 40);

/// What every node of one bundle's tree needs to know.
pub(super) struct TreeCx<'a> {
    pub details: &'a HashMap<String, Arc<RtObjectDetail>>,
    /// The sweep or its background pass is still running, so a missing detail
    /// may yet arrive.
    pub details_pending: bool,
    pub pending: Pending,
    pub pi: Option<usize>,
    pub images: &'a Arc<RtImageLocations>,
}

impl TreeCx<'_> {
    fn plan_detail(&self, sop_uid: &str) -> Option<&RtPlanDetail> {
        self.details.get(sop_uid)?.as_plan()
    }

    fn struct_detail(&self, sop_uid: &str) -> Option<&RtStructDetail> {
        self.details.get(sop_uid)?.as_struct()
    }
}

/// The node ids of one bundle's tree.
#[derive(Clone, Copy)]
struct Ids {
    base: Id,
}

impl Ids {
    fn new(bundle: &RtBundle) -> Self {
        Self {
            base: Id::unique(("rt_bundle_tree", bundle.key().unwrap_or_default())),
        }
    }

    fn node(self, kind: &str, sop_uid: &str) -> Id {
        self.base.with((kind, sop_uid))
    }

    /// Where a click on a dose reference's ROI leaves the ROI to focus.
    fn focus(self) -> Id {
        self.base.with("roi_focus")
    }
}

/// An ROI to scroll to and flash, set by clicking it in a dose reference.
#[derive(Clone, Copy)]
struct RoiFocus {
    number: i32,
    since: f64,
    scrolled: bool,
}

pub(super) fn show_bundle_body(
    ui: &mut Ui,
    bundle: &RtBundle,
    cx: &TreeCx<'_>,
    actions: &mut Vec<TreeAction>,
) {
    let ids = Ids::new(bundle);
    dose_section(ui, bundle, cx, ids, actions);
    if let Some(b) = &bundle.baseline {
        baseline_sections(ui, b, ids);
        return;
    }
    if let Some(plan) = &bundle.plan {
        plan_branch(ui, bundle, plan, cx, ids, actions);
    }
    structures_section(ui, bundle, cx, ids, actions);
}

// ---------------------------------------------------------------------------
// Branch scaffolding
// ---------------------------------------------------------------------------

/// A label the way every branch header starts: the kind, in the accent colour.
fn kind_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).strong().color(ACCENT));
}

fn weak(text: impl Into<String>) -> RichText {
    RichText::new(text).small().color(GRAY)
}

/// A top-level node: the object kind alone, unfolding to what the bundle holds
/// of it. `pending` puts a spinner beside the kind while something below may
/// still arrive.
fn top_branch(
    ui: &mut Ui,
    id: Id,
    default_open: bool,
    kind: &str,
    pending: bool,
    body: impl FnOnce(&mut Ui),
) {
    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, default_open)
        .show_header(ui, |ui| {
            kind_label(ui, kind);
            if pending {
                ui.add(egui::Spinner::new().size(10.0));
                ui.ctx().request_repaint();
            }
        })
        .body(body);
}

/// Where an object's inside would go while its detail is not in.
fn detail_missing(ui: &mut Ui, pending: bool) {
    ui.label(
        weak(if pending {
            "Details are being fetched in the background…"
        } else {
            "Details could not be read — press ↻ to retry"
        })
        .italics(),
    );
}

/// A sub-branch that is always ready, open by default.
fn sub_branch(ui: &mut Ui, id: Id, header: impl FnOnce(&mut Ui), body: impl FnOnce(&mut Ui)) {
    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, true)
        .show_header(ui, header)
        .body(body);
}

/// Open (or close) a collapsing node from outside its own frame.
fn set_open(ui: &Ui, id: Id, open: bool) {
    let mut state =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    state.set_open(open);
    state.store(ui.ctx());
}

/// The ⋮ at the end of a header line.
fn node_menu(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.menu_button(RichText::new("⋮").color(GRAY), add)
        .response
        .on_hover_text("Actions");
}

// ---------------------------------------------------------------------------
// Dose
// ---------------------------------------------------------------------------

fn dose_section(
    ui: &mut Ui,
    bundle: &RtBundle,
    cx: &TreeCx<'_>,
    ids: Ids,
    actions: &mut Vec<TreeAction>,
) {
    let retrieving = bundle.doses.is_empty() && cx.pending.doses;
    let kind = if bundle.baseline.is_some() {
        "Dose"
    } else {
        "RT Dose"
    };
    top_branch(ui, ids.node("dose", ""), true, kind, retrieving, |ui| {
        dose_body(ui, bundle, cx, actions);
        if let Some(b) = &bundle.baseline
            && b.cutouts > 0
        {
            ui.label(weak(format!("DVH dose volumes: {} (not used)", b.cutouts)))
                .on_hover_text(
                    "Small per-structure dose cutouts the planning system computes for its \
                     own DVHs. The viewer computes DVHs from the plan dose instead.",
                );
        }
    });
}

// ---------------------------------------------------------------------------
// Dose baseline (plan-73)
// ---------------------------------------------------------------------------

/// What a dose baseline holds besides its doses: its segmentations, the image
/// sets it references and the vendor's plan, which is not interpreted.
fn baseline_sections(ui: &mut Ui, b: &BaselineInfo, ids: Ids) {
    let mut seg_series: Vec<&str> = b.segs.iter().map(|s| s.series_uid.as_str()).collect();
    seg_series.sort_unstable();
    seg_series.dedup();
    top_branch(
        ui,
        ids.node("baseline_segs", ""),
        false,
        "Structures",
        false,
        |ui| {
            if b.segs.is_empty() {
                ui.label(weak("No segmentation").italics());
                return;
            }
            ui.label(format!(
                "{} SEG instance{} in {} series",
                b.segs.len(),
                if b.segs.len() == 1 { "" } else { "s" },
                seg_series.len()
            ))
            .on_hover_text(
                "Segments in another frame of reference than the dose are placed through the \
             baseline's registrations when it is viewed; ones no registration reaches are \
             not shown.",
            );
            if !b.regs.is_empty() {
                ui.label(weak(format!("{} registration(s)", b.regs.len())));
            }
        },
    );
    top_branch(
        ui,
        ids.node("baseline_images", ""),
        false,
        "Images",
        false,
        |ui| {
            if b.image_series.is_empty() {
                ui.label(weak("No image set").italics());
                return;
            }
            for s in &b.image_series {
                ui.label(format!(
                    "{} · {} image{}",
                    modality_of_class(&s.sop_class_uid),
                    s.instances,
                    if s.instances == 1 { "" } else { "s" }
                ))
                .on_hover_text(RichText::new(&s.series_uid).monospace().small());
            }
            ui.label(weak(
                "The set in the dose's frame of reference is the canvas; the others are \
             alternate backgrounds.",
            ));
        },
    );
    ui.horizontal(|ui| {
        kind_label(ui, "Plan");
        let mut text = "vendor-private, not shown".to_owned();
        if b.private_objects > 0 {
            text.push_str(&format!(" · {} object(s)", b.private_objects));
        }
        ui.label(weak(text));
    });
}

/// A short modality for an image storage class, for the Images branch.
fn modality_of_class(sop_class_uid: &str) -> &'static str {
    match sop_class_uid {
        "1.2.840.10008.5.1.4.1.1.2" | "1.2.840.10008.5.1.4.1.1.2.1" => "CT",
        "1.2.840.10008.5.1.4.1.1.4" | "1.2.840.10008.5.1.4.1.1.4.1" => "MR",
        "1.2.840.10008.5.1.4.1.1.128" | "1.2.840.10008.5.1.4.1.1.130" => "PT",
        _ => "Image",
    }
}

fn dose_body(ui: &mut Ui, bundle: &RtBundle, cx: &TreeCx<'_>, actions: &mut Vec<TreeAction>) {
    if bundle.doses.is_empty() {
        let text = if cx.pending.doses {
            "Retrieving doses…"
        } else {
            "No RT Dose"
        };
        ui.label(weak(text).italics());
        return;
    }
    let plan_detail = bundle
        .plan
        .as_ref()
        .and_then(|p| cx.plan_detail(&p.sop_uid));

    if bundle.doses.len() == 1 {
        dose_line(
            ui,
            bundle,
            &bundle.doses[0],
            false,
            plan_detail,
            cx,
            actions,
        );
        return;
    }

    let anchor = initial_dose_selection(&bundle.doses).0.sop_uid.as_str();
    let beam_doses = bundle
        .doses
        .iter()
        .filter(|d| d.referenced_beam_number.is_some())
        .count();
    let mut summary = format!("{} doses", bundle.doses.len());
    if let Some(note) = topology_note(&bundle.doses) {
        summary.push(' ');
        summary.push_str(note);
    }
    if beam_doses > 0 {
        summary.push_str(&format!(" · {beam_doses} beam dose(s)"));
    }
    ui.label(weak(summary));

    // PLAN-family doses first, then the rest, each group in assembly order.
    let mut order: Vec<&RtDoseInfo> = bundle.doses.iter().collect();
    order.sort_by_key(|d| !d.is_plan_family());
    for d in order {
        dose_line(ui, bundle, d, d.sop_uid == anchor, plan_detail, cx, actions);
    }
}

/// What the PLAN doses' layout means for viewing them, when there are several.
fn topology_note(doses: &[RtDoseInfo]) -> Option<&'static str> {
    match classify_plan_doses(doses) {
        PlanDoseTopology::Single => None,
        PlanDoseTopology::DisjointTiles => Some("· disjoint tiles, summed"),
        PlanDoseTopology::Overlapping => Some("· overlapping, choose in viewer"),
    }
}

fn dose_line(
    ui: &mut Ui,
    bundle: &RtBundle,
    dose: &RtDoseInfo,
    is_anchor: bool,
    plan: Option<&RtPlanDetail>,
    cx: &TreeCx<'_>,
    actions: &mut Vec<TreeAction>,
) {
    let resp = ui
        .horizontal_wrapped(|ui| {
            // With one dose there is no choice to mark.
            if bundle.doses.len() > 1 {
                if is_anchor {
                    ui.label(RichText::new("●").color(ACCENT))
                        .on_hover_text("Loaded first when the bundle is viewed");
                } else {
                    ui.label(RichText::new("○").color(GRAY));
                }
            }
            ui.label(dose_title(dose, plan));
            let grid = grid_text(dose);
            if !grid.is_empty() {
                ui.label(weak(format!("│ {grid}")));
            }
            node_menu(ui, |ui| dose_menu(ui, bundle, dose, cx, actions));
        })
        .response;
    resp.on_hover_ui(|ui| {
        ui.label(dose.selection_label());
        if !dose.frame_of_reference_uid.is_empty() {
            ui.label(format!(
                "Frame of Reference: {}",
                dose.frame_of_reference_uid
            ));
        }
        if let Some((min, max)) = dose.extent_mm {
            ui.label(format!(
                "Extent: [{:.1}, {:.1}, {:.1}] – [{:.1}, {:.1}, {:.1}] mm",
                min[0], min[1], min[2], max[0], max[1], max[2]
            ));
        }
        ui.label(RichText::new(&dose.sop_uid).monospace().small());
    });
}

/// `PLAN · PHYSICAL · "Final calc"`, or for a beam dose
/// `BEAM · Beam 3 "G181" · PHYSICAL`.
fn dose_title(dose: &RtDoseInfo, plan: Option<&RtPlanDetail>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if dose.encoding == DoseEncoding::ParametricMap {
        // `RTPLAN_DOSE · PHYSICAL · Parametric Map` (plan-73).
        parts.push(if dose.content_label.is_empty() {
            "DOSE".to_owned()
        } else {
            dose.content_label.clone()
        });
        if !dose.dose_type.is_empty() {
            parts.push(dose.dose_type.clone());
        }
        parts.push("Parametric Map".to_owned());
        return parts.join(" · ");
    }
    parts.push(if dose.dose_summation_type.is_empty() {
        "DOSE".to_owned()
    } else {
        dose.dose_summation_type.clone()
    });
    if let Some(n) = dose.referenced_beam_number {
        match plan.and_then(|p| beam_for_dose(dose, p)) {
            Some(b) if !b.name.is_empty() => parts.push(format!("Beam {n} \"{}\"", b.name)),
            _ => parts.push(format!("Beam {n}")),
        }
    }
    if !dose.dose_type.is_empty() {
        parts.push(dose.dose_type.clone());
    }
    if !dose.dose_comment.is_empty() {
        parts.push(format!("\"{}\"", dose.dose_comment));
    }
    parts.join(" · ")
}

/// `120×98×75 · 2.5×2.5×3 mm · GY`, with the parts the dose does not state
/// left out.
fn grid_text(dose: &RtDoseInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(g) = dose.grid {
        parts.push(format!("{}×{}×{}", g.cols, g.rows, g.frames));
        if let Some([row_sp, col_sp]) = g.pixel_spacing_mm {
            let mut sp = format!("{}×{}", num(col_sp), num(row_sp));
            if let Some(dz) = g.slice_step_mm.filter(|_| g.frames > 1) {
                sp.push_str(&format!("×{}", num(dz)));
            }
            parts.push(format!("{sp} mm"));
        }
    }
    if !dose.dose_units.is_empty() {
        parts.push(dose.dose_units.clone());
    }
    parts.join(" · ")
}

fn dose_menu(
    ui: &mut Ui,
    bundle: &RtBundle,
    dose: &RtDoseInfo,
    cx: &TreeCx<'_>,
    actions: &mut Vec<TreeAction>,
) {
    let Some(pi) = cx.pi else {
        ui.label(weak("Not available: patient not in the tree"));
        return;
    };
    if ui
        .add_enabled(!cx.pending.any(), egui::Button::new("View this dose"))
        .on_disabled_hover_text("Wait for the RT query to finish")
        .clicked()
    {
        if let Some(action) = super::view_dose_action(bundle, dose, pi, cx.images) {
            actions.push(action);
        }
        ui.close();
    }
    let (label, modality) = match dose.encoding {
        DoseEncoding::RtDose => ("Open RT Dose attributes", "RTDOSE"),
        DoseEncoding::ParametricMap => ("Open Parametric Map attributes", "RT"),
    };
    if ui.button(label).clicked() {
        actions.push(open_attributes(
            &dose.study_uid,
            &dose.series_uid,
            &dose.sop_uid,
            &dose.sop_class_uid,
            modality,
            pi,
        ));
        ui.close();
    }
}

// ---------------------------------------------------------------------------
// Plan
// ---------------------------------------------------------------------------

fn plan_branch(
    ui: &mut Ui,
    bundle: &RtBundle,
    plan: &RtPlanInfo,
    cx: &TreeCx<'_>,
    ids: Ids,
    actions: &mut Vec<TreeAction>,
) {
    let detail = cx.plan_detail(&plan.sop_uid);
    let ss_detail = bundle
        .structure_set
        .as_ref()
        .and_then(|s| cx.struct_detail(&s.sop_uid));
    // A structure set detail may still arrive: ROI links wait for it.
    let ss_pending = bundle.structure_set.is_some() && ss_detail.is_none() && cx.details_pending;

    let fetching = detail.is_none() && cx.details_pending;
    top_branch(
        ui,
        ids.node("plan", &plan.sop_uid),
        false,
        "RT Plan",
        fetching,
        |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(super::plan_names(plan));
                let date = crate::dicomhelper::datetime::format_dicom_datetime(
                    &plan.plan_date,
                    &plan.plan_time,
                );
                if !date.is_empty() {
                    ui.label(weak(format!("· {date}")));
                }
                match detail {
                    Some(d) => {
                        ui.label(weak(format!("· {}", plan_line(d))));
                    }
                    None => {
                        if let Some(beams) = super::tx_beams(plan) {
                            ui.label(weak(format!("· {beams}")));
                        }
                    }
                }
                node_menu(ui, |ui| plan_menu(ui, bundle, plan, cx, actions));
            });
            let Some(d) = detail else {
                detail_missing(ui, cx.details_pending);
                return;
            };
            if !d.description.is_empty() {
                ui.label(weak(&d.description).italics());
            }
            dose_refs_branch(ui, bundle, plan, d, ss_detail, ss_pending, ids);
            beams_branch(ui, plan, d, ids);
        },
    );
}

fn plan_menu(
    ui: &mut Ui,
    bundle: &RtBundle,
    plan: &RtPlanInfo,
    cx: &TreeCx<'_>,
    actions: &mut Vec<TreeAction>,
) {
    let Some(pi) = cx.pi else {
        ui.label(weak("Not available: patient not in the tree"));
        return;
    };
    if ui
        .add_enabled(!cx.pending.any(), egui::Button::new("View plan"))
        .on_disabled_hover_text("Wait for the RT query to finish")
        .clicked()
    {
        actions.push(super::view_plan_action(bundle, plan, pi, cx.images));
        ui.close();
    }
    if ui.button("Open RT Plan attributes").clicked() {
        actions.push(open_attributes(
            &plan.study_uid,
            &plan.series_uid,
            &plan.sop_uid,
            &plan.sop_class_uid,
            "RTPLAN",
            pi,
        ));
        ui.close();
    }
}

fn dose_refs_branch(
    ui: &mut Ui,
    bundle: &RtBundle,
    plan: &RtPlanInfo,
    detail: &RtPlanDetail,
    ss: Option<&RtStructDetail>,
    ss_pending: bool,
    ids: Ids,
) {
    if detail.dose_refs.is_empty() {
        ui.label(weak("No dose references").italics());
        return;
    }
    sub_branch(
        ui,
        ids.node("dref", &plan.sop_uid),
        |ui| {
            ui.label(
                RichText::new(format!("Dose References ({})", detail.dose_refs.len())).strong(),
            );
        },
        |ui| {
            for r in &detail.dose_refs {
                dose_ref_line(ui, bundle, r, ss, ss_pending, ids);
            }
        },
    );
}

fn dose_ref_line(
    ui: &mut Ui,
    bundle: &RtBundle,
    r: &DoseRefSummary,
    ss: Option<&RtStructDetail>,
    ss_pending: bool,
    ids: Ids,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(r.number.to_string()).monospace().color(GRAY));
        let kind = [r.ref_type.as_str(), r.structure_type.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        if !kind.is_empty() {
            ui.label(weak(kind));
        }
        if !r.description.is_empty() {
            ui.label(format!("\"{}\"", r.description));
        }
        if let Some(dose) = dose_ref_dose(r) {
            ui.label(RichText::new(dose).color(ACCENT));
        }
        match roi_for(r, ss) {
            RoiLink::Resolved(roi) => {
                ui.label(weak("→"));
                swatch(ui, roi.color);
                let text = if roi.interpreted_type.is_empty() {
                    format!("ROI {} - {}", roi.number, roi.name)
                } else {
                    format!(
                        "ROI {} - {} [{}]",
                        roi.number, roi.name, roi.interpreted_type
                    )
                };
                if ui.link(text).on_hover_text("Show in Structures").clicked() {
                    focus_roi(ui, bundle, ss, roi, ids);
                }
            }
            RoiLink::StructureSetUnknown(n) => {
                ui.label(weak(format!("→ ROI {n}")));
                if ss_pending {
                    ui.add(egui::Spinner::new().size(10.0));
                }
            }
            RoiLink::NotInStructureSet(n) => {
                ui.label(RichText::new(format!("⚠ ROI {n} not in structure set")).color(WARN))
                    .on_hover_text(
                        "The plan's dose reference names an ROI number the bundle's \
                         structure set does not define",
                    );
            }
            RoiLink::None => {
                if let Some(p) = r.point_mm {
                    ui.label(weak(format!(
                        "→ ({:.1}, {:.1}, {:.1}) mm",
                        p[0], p[1], p[2]
                    )));
                }
            }
        }
    });
}

/// `Rx 70.00 Gy` for a target, `max 75.00 Gy` for an organ at risk.
fn dose_ref_dose(r: &DoseRefSummary) -> Option<String> {
    if let Some(rx) = r.prescription_gy {
        return Some(format!("Rx {rx:.2} Gy"));
    }
    if let Some(max) = r.max_gy.or(r.delivery_max_gy) {
        return Some(format!("max {max:.2} Gy"));
    }
    r.min_gy.map(|min| format!("min {min:.2} Gy"))
}

/// Open the Structures branch (and the type group holding `roi`), and leave
/// the ROI to be scrolled to and flashed when it is drawn.
fn focus_roi(ui: &Ui, bundle: &RtBundle, ss: Option<&RtStructDetail>, roi: &RoiSummary, ids: Ids) {
    let Some(info) = &bundle.structure_set else {
        return;
    };
    set_open(ui, ids.node("ss", &info.sop_uid), true);
    if ss.is_some_and(|s| s.rois.len() > GROUP_ROIS_ABOVE) {
        let group = RoiGroup::of(&roi.interpreted_type);
        set_open(ui, ids.node(group.label(), &info.sop_uid), true);
    }
    let focus = RoiFocus {
        number: roi.number,
        since: ui.input(|i| i.time),
        scrolled: false,
    };
    ui.data_mut(|d| d.insert_temp(ids.focus(), focus));
}

fn beams_branch(ui: &mut Ui, plan: &RtPlanInfo, detail: &RtPlanDetail, ids: Ids) {
    if !detail.has_beam_sequence {
        ui.label(weak("No beams (no Beam Sequence — a brachy plan?)").italics());
        return;
    }
    let setup = detail.beams.iter().filter(|b| b.is_setup()).count();
    let tx = detail.beams.len() - setup;
    sub_branch(
        ui,
        ids.node("beams", &plan.sop_uid),
        |ui| {
            let mut title = format!("Beams ({tx}");
            if setup > 0 {
                title.push_str(&format!(" + {setup} setup"));
            }
            title.push(')');
            ui.label(RichText::new(title).strong());
            if detail.is_ion {
                ui.label(weak("· ion"));
            }
        },
        |ui| {
            for b in &detail.beams {
                beam_line(ui, b);
            }
        },
    );
}

fn beam_line(ui: &mut Ui, b: &BeamSummary) {
    let resp = ui
        .horizontal_wrapped(|ui| {
            if b.is_setup() {
                ui.disable();
            }
            number_label(ui, b.number);
            ui.label(if b.name.is_empty() {
                "—"
            } else {
                b.name.as_str()
            });
            if b.is_setup() {
                ui.label(weak("SETUP"));
            }
            let mut parts: Vec<String> = Vec::new();
            if let Some(g) = gantry_text(b) {
                parts.push(g);
            }
            if let Some(c) = b.collimator_deg {
                parts.push(format!("Coll {}°", num(c)));
            }
            if let Some(c) = b.couch_deg {
                parts.push(format!("Couch {}°", num(c)));
            }
            if b.control_points > 0 {
                parts.push(format!("{} CP", b.control_points));
            }
            if let Some(m) = b.meterset {
                let unit = if b.meterset_unit.is_empty() {
                    "MU"
                } else {
                    b.meterset_unit.as_str()
                };
                parts.push(format!("{m:.1} {unit}"));
            }
            let energy = energy_text(b);
            if !energy.is_empty() {
                parts.push(energy);
            }
            if !parts.is_empty() {
                ui.label(weak(parts.join(" · ")));
            }
        })
        .response;
    resp.on_hover_ui(|ui| {
        ui.label(RichText::new(format!("Beam {} — {}", b.number, b.name)).strong());
        if !b.description.is_empty() {
            ui.label(&b.description);
        }
        if !b.machine.is_empty() {
            ui.label(format!("Machine: {}", b.machine));
        }
        let kind = [
            b.beam_type.as_str(),
            b.radiation_type.as_str(),
            b.delivery_type.as_str(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        if !kind.is_empty() {
            ui.label(kind);
        }
        if let Some(gy) = b.beam_dose_gy {
            ui.label(format!("Beam dose: {gy:.3} Gy / fraction"));
        }
    });
}

// ---------------------------------------------------------------------------
// Structures
// ---------------------------------------------------------------------------

fn structures_section(
    ui: &mut Ui,
    bundle: &RtBundle,
    cx: &TreeCx<'_>,
    ids: Ids,
    actions: &mut Vec<TreeAction>,
) {
    let Some(ss) = &bundle.structure_set else {
        // The plan references a structure set that has not turned up.
        if bundle
            .plan
            .as_ref()
            .and_then(|p| p.referenced_rtstruct_uid.as_ref())
            .is_some()
        {
            top_branch(
                ui,
                ids.node("ss", ""),
                false,
                "RT Structure Set",
                cx.pending.structures,
                |ui| {
                    let text = if cx.pending.structures {
                        "Retrieving structure set…"
                    } else {
                        "Referenced structure set not available"
                    };
                    ui.label(weak(text).italics());
                },
            );
        }
        return;
    };
    let detail = cx.struct_detail(&ss.sop_uid);
    let plan_detail = bundle
        .plan
        .as_ref()
        .and_then(|p| cx.plan_detail(&p.sop_uid));

    let fetching = detail.is_none() && cx.details_pending;
    top_branch(
        ui,
        ids.node("ss", &ss.sop_uid),
        false,
        "RT Structure Set",
        fetching,
        |ui| {
            ui.horizontal_wrapped(|ui| {
                if !ss.ss_label.is_empty() {
                    ui.label(&ss.ss_label);
                }
                let n = detail.map_or(ss.num_rois, |d| d.rois.len());
                ui.label(weak(format!("· {n} ROI{}", if n == 1 { "" } else { "s" })));
                let date =
                    crate::dicomhelper::datetime::format_dicom_datetime(&ss.ss_date, &ss.ss_time);
                if !date.is_empty() {
                    ui.label(weak(format!("· {date}")));
                }
                node_menu(ui, |ui| structures_menu(ui, ss, cx, actions));
            });
            let Some(d) = detail else {
                detail_missing(ui, cx.details_pending);
                return;
            };
            roi_list(ui, ss, d, plan_detail, ids);
        },
    );
}

fn structures_menu(ui: &mut Ui, ss: &RtStructInfo, cx: &TreeCx<'_>, actions: &mut Vec<TreeAction>) {
    let Some(pi) = cx.pi else {
        ui.label(weak("Not available: patient not in the tree"));
        return;
    };
    if ui.button("View structure set").clicked() {
        actions.push(TreeAction::ViewRtStructureSetFromBundle {
            pi,
            study_uid: ss.study_uid.clone(),
            series_uid: ss.series_uid.clone(),
            sop_uid: ss.sop_uid.clone(),
            sop_class_uid: ss.sop_class_uid.clone(),
        });
        ui.close();
    }
    if ui.button("Open RT Structure Set attributes").clicked() {
        actions.push(open_attributes(
            &ss.study_uid,
            &ss.series_uid,
            &ss.sop_uid,
            &ss.sop_class_uid,
            "RTSTRUCT",
            pi,
        ));
        ui.close();
    }
}

fn roi_list(
    ui: &mut Ui,
    ss: &RtStructInfo,
    detail: &RtStructDetail,
    plan: Option<&RtPlanDetail>,
    ids: Ids,
) {
    if detail.rois.is_empty() {
        ui.label(weak("No ROIs").italics());
        return;
    }
    let marks = plan.map(refs_by_roi).unwrap_or_default();
    let mut focus: Option<RoiFocus> = ui.data(|d| d.get_temp(ids.focus()));
    let order = rois_display_order(detail);

    if detail.rois.len() <= GROUP_ROIS_ABOVE {
        for i in order {
            roi_line(ui, &detail.rois[i], &marks, &mut focus);
        }
    } else {
        for group in [RoiGroup::Targets, RoiGroup::Organs, RoiGroup::Other] {
            let members: Vec<usize> = order
                .iter()
                .copied()
                .filter(|&i| RoiGroup::of(&detail.rois[i].interpreted_type) == group)
                .collect();
            if members.is_empty() {
                continue;
            }
            let id = ids.node(group.label(), &ss.sop_uid);
            egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                id,
                group == RoiGroup::Targets,
            )
            .show_header(ui, |ui| {
                ui.label(RichText::new(format!("{} ({})", group.label(), members.len())).strong());
            })
            .body(|ui| {
                for i in members {
                    roi_line(ui, &detail.rois[i], &marks, &mut focus);
                }
            });
        }
    }

    // Write back what the lines did with the focus: scrolled to, or expired.
    ui.data_mut(|d| match focus {
        Some(f) => {
            d.insert_temp(ids.focus(), f);
        }
        None => d.remove::<RoiFocus>(ids.focus()),
    });
}

fn roi_line(
    ui: &mut Ui,
    roi: &RoiSummary,
    marks: &HashMap<i32, Vec<&DoseRefSummary>>,
    focus: &mut Option<RoiFocus>,
) {
    let inner = ui.horizontal(|ui| {
        swatch(ui, roi.color);
        number_label(ui, roi.number);
        ui.label(&roi.name);
        if !roi.interpreted_type.is_empty() {
            ui.add_space(8.0);
            ui.label(weak(&roi.interpreted_type));
        }
        if let Some(refs) = marks.get(&roi.number) {
            ui.label(RichText::new(roi_mark(refs)).small().color(ACCENT))
                .on_hover_text("Named by the plan's dose reference(s)");
        }
    });
    let resp = inner.response;
    if !roi.generation_algorithm.is_empty() {
        resp.clone()
            .on_hover_text(format!("Generation: {}", roi.generation_algorithm));
    }

    let Some(f) = focus.as_mut().filter(|f| f.number == roi.number) else {
        return;
    };
    if !f.scrolled {
        resp.scroll_to_me(Some(egui::Align::Center));
        f.scrolled = true;
    }
    let age = ui.input(|i| i.time) - f.since;
    if age < FOCUS_SECS {
        let alpha = (1.0 - age / FOCUS_SECS) as f32;
        ui.painter().rect_filled(
            resp.rect.expand(1.0),
            2.0,
            ui.visuals().selection.bg_fill.gamma_multiply(0.5 * alpha),
        );
        ui.ctx().request_repaint();
    } else {
        *focus = None;
    }
}

/// `◂ Rx 70 Gy (DR 1)`, or `◂ DR 2, DR 5` for references without a
/// prescription.
fn roi_mark(refs: &[&DoseRefSummary]) -> String {
    let parts: Vec<String> = refs
        .iter()
        .map(|r| match r.prescription_gy {
            Some(rx) => format!("Rx {} Gy (DR {})", num(rx), r.number),
            None => format!("DR {}", r.number),
        })
        .collect();
    format!("◂ {}", parts.join(", "))
}

/// A beam's or ROI's number ahead of its name, set off by a dash: `3 -`.
fn number_label(ui: &mut Ui, number: i32) {
    ui.label(RichText::new(format!("{number} -")).monospace().color(GRAY));
}

/// A small square in the ROI's display colour; an outline when it has none.
fn swatch(ui: &mut Ui, color: Option<[u8; 3]>) {
    let size = egui::Vec2::splat(ui.text_style_height(&egui::TextStyle::Small) * 0.8);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    match color {
        Some([r, g, b]) => {
            ui.painter()
                .rect_filled(rect, 2.0, Color32::from_rgb(r, g, b));
        }
        None => {
            ui.painter().rect_stroke(
                rect,
                2.0,
                egui::Stroke::new(1.0, GRAY),
                egui::StrokeKind::Inside,
            );
        }
    }
}

/// A number without trailing zeros: `2.5`, `3`, `70`.
fn num(v: f32) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DoseGrid;

    fn dose() -> RtDoseInfo {
        RtDoseInfo {
            sop_uid: "D1".to_owned(),
            study_uid: String::new(),
            series_uid: String::new(),
            sop_class_uid: String::new(),
            dose_comment: String::new(),
            dose_type: "PHYSICAL".to_owned(),
            dose_summation_type: "PLAN".to_owned(),
            referenced_plan_uid: None,
            referenced_rtstruct_uid: None,
            referenced_beam_number: None,
            frame_of_reference_uid: String::new(),
            extent_mm: None,
            grid: None,
            dose_units: String::new(),
            encoding: crate::model::DoseEncoding::RtDose,
            content_label: String::new(),
        }
    }

    #[test]
    fn the_grid_reads_columns_first_with_its_spacing_and_units() {
        let mut d = dose();
        assert_eq!(grid_text(&d), "");
        d.grid = Some(DoseGrid {
            cols: 120,
            rows: 98,
            frames: 75,
            pixel_spacing_mm: Some([2.5, 2.0]),
            slice_step_mm: Some(3.0),
        });
        d.dose_units = "GY".to_owned();
        assert_eq!(grid_text(&d), "120×98×75 · 2×2.5×3 mm · GY");
    }

    #[test]
    fn a_dose_title_names_its_beam_once_the_plan_is_in() {
        let mut d = dose();
        d.dose_comment = "Final".to_owned();
        assert_eq!(dose_title(&d, None), "PLAN · PHYSICAL · \"Final\"");
        d.dose_summation_type = "BEAM".to_owned();
        d.referenced_beam_number = Some(3);
        d.dose_comment.clear();
        assert_eq!(dose_title(&d, None), "BEAM · Beam 3 · PHYSICAL");
    }

    #[test]
    fn roi_marks_list_prescriptions_first_class() {
        let r = |n, rx| DoseRefSummary {
            number: n,
            description: String::new(),
            ref_type: String::new(),
            structure_type: String::new(),
            roi_number: Some(3),
            prescription_gy: rx,
            min_gy: None,
            max_gy: None,
            delivery_max_gy: None,
            point_mm: None,
        };
        let (a, b) = (r(1, Some(70.0)), r(2, None));
        assert_eq!(roi_mark(&[&a, &b]), "◂ Rx 70 Gy (DR 1), DR 2");
        assert_eq!(dose_ref_dose(&a).as_deref(), Some("Rx 70.00 Gy"));
        assert_eq!(dose_ref_dose(&b), None);
    }
}
