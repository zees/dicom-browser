use std::sync::Arc;

use egui::{Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};
use egui_extras::{Column, TableBuilder};

use crate::config::OrientationMarker;
use crate::model::{
    LEAF_MOVE_EPS_MM, MetersetSource, MetersetUnit, RtMlcDefinition, RtPlan, RtPlanBeam,
    SegmentMeterset,
};
use crate::ui::mlc_fluence;

pub(super) const TEXT_PRIMARY: Color32 = Color32::from_rgb(235, 235, 235);
pub(super) const TEXT_SECONDARY: Color32 = Color32::from_rgb(205, 205, 205);
const TAB_STROKE: Color32 = Color32::from_rgb(96, 96, 96);
/// Cell background for leaf values that changed versus the previous control
/// point (amber 240/180/50 at ~27% alpha, premultiplied so it can be `const`).
const CHANGED_BG: Color32 = Color32::from_rgba_premultiplied(66, 49, 14, 70);

// ── Viewer state ─────────────────────────────────────────────────────────────

pub struct MlcView {
    /// `None` until the worker delivers the parsed plan, and permanently so when
    /// the plan could not be fetched or parsed.
    pub plan: Option<RtPlan>,
    pub selected_beam: usize,
    pub selected_cp: usize,
    pub zoom: f32,
    /// When true the aperture is rotated by the planned collimator angle; when
    /// false it is drawn upright (0°), ignoring the rotation.
    pub apply_collimator: bool,
    pub fluence: mlc_fluence::FluenceSettings,
    /// Share of the side column's flexible height given to the beam table; the
    /// leaf table takes the rest. Dragged by the splitter between the two.
    beam_split: f32,
    /// Recomputed lazily by `mlc_fluence::ensure`; `None` until the fluence layer
    /// is switched on, or when the beam has no usable MLC.
    fluence_cache: Option<mlc_fluence::FluenceCache>,
    /// Whether the room's-eye linac badge is drawn over the aperture — the same
    /// setting that governs the MPR viewer's corner figures, taken from the
    /// config at construction and updated live by
    /// [`Self::set_orientation_marker`].
    pub orientation_marker: OrientationMarker,
    /// Per-segment meterset of the beam it is tagged with. Cached rather than
    /// derived per frame: `segment_meterset` allocates, and it logs a warning for
    /// a plan without usable weights — once per frame would fill the log.
    meterset: Option<(usize, SegmentMeterset)>,
    /// Beam Number asked for before the plan arrived (the plan is parsed on a
    /// worker thread, so a caller that opens the viewer on a particular beam
    /// always asks first). Resolved to an index and cleared by [`Self::set_plan`].
    pending_beam_number: Option<i32>,
}

impl Default for MlcView {
    fn default() -> Self {
        Self {
            plan: None,
            selected_beam: 0,
            selected_cp: 0,
            zoom: 1.0,
            apply_collimator: true,
            fluence: mlc_fluence::FluenceSettings::default(),
            beam_split: 0.35,
            orientation_marker: crate::config::AppSettings::load_or_default().orientation_marker,
            fluence_cache: None,
            meterset: None,
            pending_beam_number: None,
        }
    }
}

impl MlcView {
    /// Attach the parsed plan once its worker reports back.
    pub fn set_plan(&mut self, plan: RtPlan) {
        self.plan = Some(plan);
        self.selected_beam = 0;
        self.selected_cp = 0;
        self.fluence_cache = None;
        self.meterset = None;
        if let Some(number) = self.pending_beam_number.take() {
            self.select_beam_number(number);
        }
    }

    /// Open on the beam with Beam Number `number` (300A,00C0). Applied at once
    /// when the plan is already loaded — re-focusing an MLC tab that is already
    /// open — and otherwise remembered until [`Self::set_plan`] delivers it.
    ///
    /// Selection is by beam *number* rather than index because callers read the
    /// number off the plan's attributes, in whatever order they list them, while
    /// the viewer indexes the Beam Sequence.
    pub fn request_beam_number(&mut self, number: i32) {
        if self.plan.is_some() {
            self.select_beam_number(number);
        } else {
            self.pending_beam_number = Some(number);
        }
    }

    /// Move the selection to the beam with Beam Number `number`; a number no
    /// beam carries leaves the selection alone.
    fn select_beam_number(&mut self, number: i32) {
        let Some(index) = self
            .plan
            .as_ref()
            .and_then(|p| p.beams.iter().position(|b| b.number == number))
        else {
            return;
        };
        self.select_beam(index);
    }

    /// Follow a live change of the orientation-marker setting, as the MPR
    /// viewer's `set_orientation_marker` does.
    pub fn set_orientation_marker(&mut self, marker: OrientationMarker) {
        self.orientation_marker = marker;
    }

    /// Select the beam at `index` (out-of-range indices are ignored), as a click
    /// on its row in the beam table would. The fluence and meterset caches are
    /// keyed by beam index and refresh themselves, so only the selection moves.
    fn select_beam(&mut self, index: usize) {
        let beam_count = self.plan.as_ref().map_or(0, |p| p.beams.len());
        if index >= beam_count {
            return;
        }
        self.selected_beam = index;
        self.selected_cp = 0;
    }

    pub fn show(&mut self, ui: &mut Ui) {
        draw_mlc_view(ui, self);
        // A sibling window rather than inline controls, so the viewer's centre
        // pane cannot be widened by them. Only the active tab draws, so two open
        // MLC tabs never contend for it.
        mlc_fluence::options_window(ui.ctx(), &mut self.fluence);
    }
}

// ── MLC view renderer ────────────────────────────────────────────────────────
//
// Two-pane layout:
//   left  — control-point detail header + the MLC aperture canvas.
//   right — plan/beam summary, the beam overview table (click to select the beam
//           whose MLC is displayed), the leaf-position table (Bank A / Bank B),
//           and a jaw-position table. The beam/leaf boundary is draggable.

fn draw_mlc_view(ui: &mut Ui, state: &mut MlcView) {
    let Some(plan) = state.plan.as_ref() else {
        ui.label(
            RichText::new("Could not read the RT Plan.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };
    if plan.beams.is_empty() {
        ui.label(
            RichText::new("No beams in RT Plan.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    // Keep the selection within bounds (the plan never changes once loaded, but
    // guard anyway so indexing below is always safe).
    let beam_count = plan.beams.len();
    if state.selected_beam >= beam_count {
        state.selected_beam = beam_count - 1;
    }

    // Carve the available area into two fixed sub-rects and render each pane
    // into its own child UI. We then claim exactly `outer` once. Driving the
    // layout from explicit rects (rather than `ui.separator()` between flexible
    // children) keeps the content size pinned to the available size, so nothing
    // here can widen the pane it is drawn into.
    let outer = ui.available_rect_before_wrap();
    if outer.width() < 40.0 || outer.height() < 40.0 {
        return;
    }

    // The side column takes a share of the width (capped at a comfortable
    // maximum); the centre absorbs the remainder. Because the two widths plus
    // the gap sum to exactly `outer.width()`, the sub-rects always fit inside
    // `outer`.
    let gap = 8.0;
    let usable = outer.width() - gap;
    let right_w = (usable * 0.32).clamp(180.0, 330.0).min(usable * 0.6);
    let center_w = usable - right_w;

    let center_rect = Rect::from_min_size(outer.min, Vec2::new(center_w, outer.height()));
    let right_rect = Rect::from_min_size(
        Pos2::new(center_rect.max.x + gap, outer.min.y),
        Vec2::new(right_w, outer.height()),
    );

    let td = egui::Layout::top_down(egui::Align::Min);
    ui.scope_builder(
        egui::UiBuilder::new().max_rect(center_rect).layout(td),
        |ui| draw_center(ui, state),
    );
    // Thin divider line between the panes (drawn, not laid out, so it costs no width).
    ui.painter().vline(
        center_rect.max.x + gap * 0.5,
        outer.y_range(),
        Stroke::new(1.0, TAB_STROKE),
    );
    ui.scope_builder(
        egui::UiBuilder::new().max_rect(right_rect).layout(td),
        |ui| draw_side_column(ui, state),
    );

    // Pin the consumed size to exactly the available area.
    ui.allocate_rect(outer, Sense::hover());
}

/// Classify a beam as a rotating arc or a static field. The model carries no
/// Beam Type tag, so the technique is derived from how far the gantry actually
/// travels across the control points.
fn beam_technique(beam: &RtPlanBeam) -> &'static str {
    if beam.gantry_trajectory().is_arc() {
        "ARC"
    } else {
        "STATIC"
    }
}

fn beam_display_name(beam: &RtPlanBeam) -> String {
    if beam.name.is_empty() {
        format!("Beam {}", beam.number)
    } else {
        beam.name.clone()
    }
}

/// The farthest any MLC leaf tip sits from the central axis, across every control
/// point of the beam (BLD mm). Drives both the view framing and the drawn
/// leaf-body length in the standalone viewer, so a leaf that has crossed past the
/// midline still frames and renders as a full leaf. Independent of the jaws, so
/// it works for partial-jaw plans (e.g. ASYMY with an X MLC).
fn max_leaf_travel(beam: &RtPlanBeam) -> f32 {
    beam.control_points
        .iter()
        .filter_map(|cp| cp.mlc_leaf_positions_mm.as_deref())
        .flatten()
        .fold(0.0_f32, |m, &v| m.max(v.abs()))
}

// ── Side column: plan summary, beam table, leaf table, jaws ──────────────────

/// A trimmed value, or an em dash when there is nothing to show.
fn dash_or(value: &str) -> String {
    let v = value.trim();
    if v.is_empty() {
        "—".to_owned()
    } else {
        v.to_owned()
    }
}

/// Beam overview table (mirrors the RT Plan beam overview); click to select the
/// beam whose MLC is displayed. Machine and delivery type are in the detail
/// header above the canvas — there is no room for them here.
fn draw_beam_table(ui: &mut Ui, state: &mut MlcView) {
    let Some(plan) = state.plan.as_ref() else {
        return;
    };
    let selected = state.selected_beam;
    let mut clicked: Option<usize> = None;

    egui::ScrollArea::both()
        .id_salt("mlc_beam_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            TableBuilder::new(ui)
                .id_salt("mlc_beam_table")
                .striped(true)
                .resizable(true)
                .sense(Sense::click())
                .vscroll(false)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(Column::initial(26.0).at_least(22.0)) // #
                .column(Column::initial(78.0).at_least(40.0)) // Name
                .column(Column::initial(46.0).at_least(36.0)) // Technique
                .column(Column::initial(48.0).at_least(40.0)) // Gantry start
                .column(Column::initial(48.0).at_least(40.0)) // Gantry stop
                .header(22.0, |mut h| {
                    h.col(|ui| {
                        ui.strong("#");
                    });
                    h.col(|ui| {
                        ui.strong("Name");
                    });
                    h.col(|ui| {
                        ui.strong("Tech.");
                    });
                    h.col(|ui| {
                        ui.strong("G-start°");
                    });
                    h.col(|ui| {
                        ui.strong("G-stop°");
                    });
                })
                .body(|mut body| {
                    for (i, beam) in plan.beams.iter().enumerate() {
                        let name = beam_display_name(beam);
                        let tech = beam_technique(beam);
                        let g_start = beam
                            .control_points
                            .first()
                            .map(|c| format!("{:.1}", c.gantry_angle_deg))
                            .unwrap_or_default();
                        let g_stop = if beam.control_points.len() > 1 {
                            beam.control_points
                                .last()
                                .map(|c| format!("{:.1}", c.gantry_angle_deg))
                                .unwrap_or_default()
                        } else {
                            String::new()
                        };

                        body.row(20.0, |mut row| {
                            row.set_selected(i == selected);
                            row.col(|ui| {
                                ui.label(RichText::new(beam.number.to_string()).small());
                            });
                            row.col(|ui| {
                                ui.label(RichText::new(name).small());
                            });
                            row.col(|ui| {
                                ui.label(RichText::new(tech).small());
                            });
                            row.col(|ui| {
                                ui.label(RichText::new(g_start).small());
                            });
                            row.col(|ui| {
                                ui.label(RichText::new(g_stop).small());
                            });
                            if row.response().clicked() {
                                clicked = Some(i);
                            }
                        });
                    }
                });
        });

    if let Some(i) = clicked
        && i != state.selected_beam
    {
        state.selected_beam = i;
        state.selected_cp = 0;
    }
}

// ── Center pane: detail header + canvas ──────────────────────────────────────

/// One inline "Key value" pair for the detail header. The single source of the
/// header's typography — every row of it, including the fluence row rendered by
/// [`mlc_fluence::row`], is built from this so the block reads as one.
///
/// Returns the value label's response, for callers that attach a tooltip.
pub(super) fn detail_pair(ui: &mut Ui, key: &str, value: &str) -> egui::Response {
    ui.label(RichText::new(key).small().color(TEXT_SECONDARY));
    ui.label(RichText::new(value).small().color(TEXT_PRIMARY))
}

/// Thin divider between inline detail pairs (a glyph, so it never stretches the
/// row height the way `ui.separator()` would inside a horizontal layout).
pub(super) fn detail_sep(ui: &mut Ui) {
    ui.add_space(6.0);
    ui.label(RichText::new("|").small().color(TAB_STROKE));
    ui.add_space(6.0);
}

/// The "delivered / total (+ this segment)" meterset readout for the selected
/// control point, with a tooltip saying where the numbers came from.
///
/// Always cumulative up to the control point, deliberately independent of the
/// fluence layer's integration mode: this row describes the control point, not
/// whatever range the map on screen happens to cover.
fn meterset_readout(ms: Option<&SegmentMeterset>, cp_idx: usize) -> (String, String) {
    let Some(ms) = ms.filter(|m| !m.per_segment.is_empty()) else {
        return (
            "—".to_owned(),
            "This beam has a single control point, so no meterset is delivered \
             between control points."
                .to_owned(),
        );
    };
    // MU are read in tenths; a fraction of the beam needs three decimals to
    // separate neighbouring control points of a long arc.
    let (dec, unit) = match ms.unit {
        MetersetUnit::Mu => (1_usize, "MU"),
        MetersetUnit::FractionOfBeam => (3, "× beam"),
    };
    let total = ms.total();
    let delivered: f32 = ms.per_segment[..cp_idx.min(ms.per_segment.len())]
        .iter()
        .sum();
    let mut txt = format!("{delivered:.dec$} / {total:.dec$} {unit}");
    // The increment is the segment *arriving* at this control point, so the
    // first one has none.
    if let Some(&inc) = cp_idx.checked_sub(1).and_then(|i| ms.per_segment.get(i)) {
        txt.push_str(&format!(" (+{inc:.dec$})"));
    }

    let mut hover = format!(
        "Meterset delivered by the selected control point, out of the beam's \
         {total:.dec$} {unit}; in brackets the segment arriving at it."
    );
    match ms.source {
        MetersetSource::MetersetWeight => {}
        MetersetSource::DoseReferenceCoefficient => hover.push_str(
            "\nNo cumulative meterset weights in the plan: weighted by the dose \
             reference coefficient instead.",
        ),
        MetersetSource::Uniform => hover.push_str(
            "\nNo meterset weights in the plan: every segment is assumed to carry \
             an equal share.",
        ),
    }
    if ms.unit == MetersetUnit::FractionOfBeam {
        hover.push_str("\nNo BeamMeterset in the plan: these are fractions of the beam, not MU.");
    }
    (txt, hover)
}

fn draw_center(ui: &mut Ui, state: &mut MlcView) {
    let beam_idx = state.selected_beam;
    let cp_idx = state.selected_cp;

    // `ensure` runs before the header so the fluence row shows this frame's
    // statistics rather than the previous frame's.
    if state.fluence.show {
        let Some(beam) = state.plan.as_ref().and_then(|p| p.beams.get(beam_idx)) else {
            return;
        };
        mlc_fluence::ensure(
            &mut state.fluence_cache,
            ui.ctx(),
            beam_idx,
            beam,
            cp_idx,
            &state.fluence,
        );
    } else {
        state.fluence_cache = None;
    }
    if state.meterset.as_ref().map(|(i, _)| *i) != Some(beam_idx) {
        let Some(beam) = state.plan.as_ref().and_then(|p| p.beams.get(beam_idx)) else {
            return;
        };
        state.meterset = Some((beam_idx, beam.segment_meterset()));
    }

    // Beam / control-point / fluence details, three rows in one hidden-scrollbar
    // horizontal scroll area so a long line is clipped to the pane width rather
    // than widening the window, and so all three clip alike. Computed in an inner
    // scope so the immutable borrow of the plan ends before the canvas (which
    // mutates the selection) runs.
    {
        // Disjoint field borrows: the checkboxes below mutate these while the
        // plan is borrowed immutably for the rest of the header.
        let apply_coll = &mut state.apply_collimator;
        let fluence = &mut state.fluence;
        let fluence_cache = state.fluence_cache.as_ref();
        let meterset = state.meterset.as_ref().map(|(_, m)| m);
        let Some(beam) = state.plan.as_ref().and_then(|p| p.beams.get(beam_idx)) else {
            return;
        };
        let cp_count = beam.control_points.len();
        let cp_idx = cp_idx.min(cp_count.saturating_sub(1));
        let cp = &beam.control_points[cp_idx];
        let is_arc = beam_technique(beam) == "ARC";

        let beam_label = if beam.name.is_empty() {
            format!("Beam {}", beam.number)
        } else {
            format!("{} ({})", beam.name, beam.number)
        };
        let gantry_txt = if is_arc {
            let dir = match cp
                .gantry_rotation_direction
                .trim()
                .to_ascii_uppercase()
                .as_str()
            {
                "CW" => " CW",
                "CC" => " CC",
                _ => "",
            };
            format!("{:.1}°{}", cp.gantry_angle_deg, dir)
        } else {
            format!("{:.1}°", cp.gantry_angle_deg)
        };
        let cp_txt = format!("{} / {}", cp_idx + 1, cp_count);
        // Machine and delivery type belong to the beam, not the control point,
        // so they sit on row 1 next to the beam they describe.
        let machine_txt = dash_or(&beam.treatment_machine_name);
        let delivery_txt = dash_or(&beam.treatment_delivery_type);
        let coll_real_deg = cp.collimator_angle_deg;
        let table_txt = format!("{:.1}°", cp.patient_support_angle_deg);
        let (fluence_txt, fluence_hover) = meterset_readout(meterset, cp_idx);

        egui::ScrollArea::horizontal()
            .id_salt("mlc_detail_scroll")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                // Row 1 — what the control-point selection does not change.
                ui.horizontal(|ui| {
                    detail_pair(ui, "Beam", &beam_label);
                    detail_sep(ui);
                    detail_pair(ui, "Machine", &machine_txt);
                    detail_sep(ui);
                    detail_pair(ui, "Delivery", &delivery_txt);
                    detail_sep(ui);
                    // Collimator, gated by a checkbox. When disabled the angle is
                    // shown as 0° with the real planned angle in parentheses, and
                    // the aperture below is drawn upright.
                    ui.checkbox(apply_coll, "");
                    ui.label(RichText::new("Collimator").small().color(TEXT_SECONDARY));
                    let coll_txt = if *apply_coll {
                        format!("{:.1}°", coll_real_deg)
                    } else {
                        format!("0.0° ({:.1}°)", coll_real_deg)
                    };
                    ui.label(RichText::new(coll_txt).small().color(TEXT_PRIMARY));
                    detail_sep(ui);
                    detail_pair(ui, "Table", &table_txt);
                });
                // Row 2 — what it does.
                ui.horizontal(|ui| {
                    detail_pair(ui, "CP", &cp_txt);
                    detail_sep(ui);
                    detail_pair(
                        ui,
                        if is_arc { "Gantry (arc)" } else { "Gantry" },
                        &gantry_txt,
                    );
                    detail_sep(ui);
                    detail_pair(ui, "Fluence", &fluence_txt).on_hover_text(fluence_hover);
                });
                // Row 3 — the fluence layer's own controls.
                ui.horizontal(|ui| {
                    mlc_fluence::row(ui, fluence, fluence_cache);
                });
            });
    }
    mlc_fluence::notes(ui, &state.fluence, state.fluence_cache.as_ref());
    ui.add_space(2.0);
    ui.separator();

    draw_mlc_canvas(ui, state);
}

// ── Right pane: leaf-position and jaw-position tables ─────────────────────────

/// Stacks the beam table, the leaf table and the jaw table. The beam/leaf
/// boundary is a draggable splitter; the jaw block keeps a fixed height at the
/// bottom, since it is always exactly two rows. Plan identity is not repeated
/// here — it is the tab's label and tooltip.
fn draw_side_column(ui: &mut Ui, state: &mut MlcView) {
    // Jaws are two rows plus a caption; the rest is shared by the two tables.
    const JAWS_H: f32 = 104.0;
    const HANDLE_H: f32 = 8.0;
    const MIN_TABLE_H: f32 = 44.0;

    let rest = ui.available_rect_before_wrap();
    if rest.height() < 2.0 * MIN_TABLE_H {
        return;
    }
    let flexible = (rest.height() - JAWS_H - HANDLE_H).max(2.0 * MIN_TABLE_H);
    let max_beam_h = (flexible - MIN_TABLE_H).max(MIN_TABLE_H);
    let beam_h = (flexible * state.beam_split).clamp(MIN_TABLE_H.min(max_beam_h), max_beam_h);
    let leaf_h = (flexible - beam_h).max(0.0);

    let w = rest.width();
    let beam_rect = Rect::from_min_size(rest.min, Vec2::new(w, beam_h));
    let handle_rect = Rect::from_min_size(
        Pos2::new(rest.min.x, beam_rect.max.y),
        Vec2::new(w, HANDLE_H),
    );
    let leaf_rect = Rect::from_min_size(
        Pos2::new(rest.min.x, handle_rect.max.y),
        Vec2::new(w, leaf_h),
    );
    let jaw_rect = Rect::from_min_size(
        Pos2::new(rest.min.x, leaf_rect.max.y),
        Vec2::new(w, (rest.max.y - leaf_rect.max.y).max(0.0)),
    );

    let td = egui::Layout::top_down(egui::Align::Min);
    ui.scope_builder(
        egui::UiBuilder::new().max_rect(beam_rect).layout(td),
        |ui| draw_beam_table(ui, state),
    );

    // ── Splitter ─────────────────────────────────────────────────────────────
    let handle = ui.interact(
        handle_rect,
        ui.id().with("mlc_beam_split"),
        Sense::click_and_drag(),
    );
    if handle.dragged() {
        state.beam_split = ((beam_h + handle.drag_delta().y) / flexible).clamp(0.05, 0.95);
    }
    let active = handle.hovered() || handle.dragged();
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }
    ui.painter().hline(
        rest.x_range(),
        handle_rect.center().y,
        Stroke::new(
            if active { 2.0 } else { 1.0 },
            if active { TEXT_SECONDARY } else { TAB_STROKE },
        ),
    );

    ui.scope_builder(
        egui::UiBuilder::new().max_rect(leaf_rect).layout(td),
        |ui| draw_leaf_table(ui, state),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(jaw_rect).layout(td), |ui| {
        draw_jaw_table(ui, state)
    });

    // Pin the consumed size to exactly the available area.
    ui.allocate_rect(rest, Sense::hover());
}

fn draw_leaf_table(ui: &mut Ui, state: &MlcView) {
    let Some(beam) = state
        .plan
        .as_ref()
        .and_then(|p| p.beams.get(state.selected_beam))
    else {
        return;
    };
    let cp_count = beam.control_points.len();
    let cp_idx = state.selected_cp.min(cp_count.saturating_sub(1));
    let cp = &beam.control_points[cp_idx];
    let positions = cp.mlc_leaf_positions_mm.as_deref();
    // Leaf positions of the previous control point, used to highlight the leaves
    // that moved when stepping to the current one. `None` for the first CP.
    let prev_positions = cp_idx
        .checked_sub(1)
        .and_then(|i| beam.control_points.get(i))
        .and_then(|c| c.mlc_leaf_positions_mm.as_deref());

    ui.label(
        RichText::new("Leaf positions (mm)")
            .small()
            .color(TEXT_SECONDARY),
    );
    ui.add_space(2.0);

    if let Some(p) = positions.filter(|p| p.len() >= 2) {
        let pairs = p.len() / 2;
        egui::ScrollArea::vertical()
            .id_salt("mlc_leaf_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                TableBuilder::new(ui)
                    .id_salt("mlc_leaf_table")
                    .striped(true)
                    .vscroll(false)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(40.0).at_least(30.0))
                    .column(Column::remainder().at_least(45.0))
                    .column(Column::remainder().at_least(45.0))
                    .header(20.0, |mut h| {
                        h.col(|ui| {
                            ui.strong("Leaf");
                        });
                        h.col(|ui| {
                            ui.strong("Bank A");
                        });
                        h.col(|ui| {
                            ui.strong("Bank B");
                        });
                    })
                    .body(|mut body| {
                        for i in 0..pairs {
                            let a = p[i];
                            let b = p[i + pairs];
                            let changed_a = leaf_changed(prev_positions, i, a);
                            let changed_b = leaf_changed(prev_positions, i + pairs, b);
                            body.row(18.0, |mut row| {
                                row.col(|ui| {
                                    ui.label(
                                        RichText::new((i + 1).to_string()).small().monospace(),
                                    );
                                });
                                row.col(|ui| {
                                    leaf_value_cell(ui, a, changed_a);
                                });
                                row.col(|ui| {
                                    leaf_value_cell(ui, b, changed_b);
                                });
                            });
                        }
                    });
            });
    } else {
        ui.label(
            RichText::new("No MLC leaf data for this control point.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
    }
}

/// Jaw positions (X / Y) of the selected control point.
fn draw_jaw_table(ui: &mut Ui, state: &MlcView) {
    let Some(beam) = state
        .plan
        .as_ref()
        .and_then(|p| p.beams.get(state.selected_beam))
    else {
        return;
    };
    let cp_idx = state
        .selected_cp
        .min(beam.control_points.len().saturating_sub(1));
    let cp = &beam.control_points[cp_idx];

    ui.separator();
    ui.label(RichText::new("Jaws (mm)").small().color(TEXT_SECONDARY));
    ui.add_space(2.0);

    // Use the current CP, falling back to the first CP that carries jaw data.
    let jaws_x = cp
        .jaws_x_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_x_mm));
    let jaws_y = cp
        .jaws_y_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_y_mm));

    if jaws_x.is_none() && jaws_y.is_none() {
        ui.label(
            RichText::new("No jaw data for this control point.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    }

    // Rows are the jaw pairs (X, Y); columns are the two jaws of each pair.
    // Column "1"/"2" map to the IEC 61217 names X1/X2 and Y1/Y2.
    let fmt = |v: Option<f32>| {
        v.map(|x| format!("{:.1}", x))
            .unwrap_or_else(|| "—".to_owned())
    };
    TableBuilder::new(ui)
        .id_salt("mlc_jaw_table")
        .striped(true)
        .vscroll(false)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::initial(40.0).at_least(30.0))
        .column(Column::remainder().at_least(45.0))
        .column(Column::remainder().at_least(45.0))
        .header(20.0, |mut h| {
            h.col(|ui| {
                ui.strong("");
            });
            h.col(|ui| {
                ui.strong("1");
            });
            h.col(|ui| {
                ui.strong("2");
            });
        })
        .body(|mut body| {
            body.row(18.0, |mut row| {
                row.col(|ui| {
                    ui.label(RichText::new("X").small());
                });
                row.col(|ui| {
                    ui.label(RichText::new(fmt(jaws_x.map(|j| j[0]))).small().monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(fmt(jaws_x.map(|j| j[1]))).small().monospace());
                });
            });
            body.row(18.0, |mut row| {
                row.col(|ui| {
                    ui.label(RichText::new("Y").small());
                });
                row.col(|ui| {
                    ui.label(RichText::new(fmt(jaws_y.map(|j| j[0]))).small().monospace());
                });
                row.col(|ui| {
                    ui.label(RichText::new(fmt(jaws_y.map(|j| j[1]))).small().monospace());
                });
            });
        });
}

/// True when leaf-position index `idx` differs from the previous control point
/// by at least the displayed precision.
fn leaf_changed(prev: Option<&[f32]>, idx: usize, value: f32) -> bool {
    prev.and_then(|pp| pp.get(idx))
        .map(|&old| (old - value).abs() > LEAF_MOVE_EPS_MM)
        .unwrap_or(false)
}

/// A leaf-position value cell; paints a highlight behind the value when the leaf
/// moved relative to the previous control point.
fn leaf_value_cell(ui: &mut Ui, value: f32, changed: bool) {
    if changed {
        ui.painter().rect_filled(ui.max_rect(), 0.0, CHANGED_BG);
    }
    ui.label(RichText::new(format!("{:.1}", value)).small().monospace());
}

// ── MLC aperture canvas ──────────────────────────────────────────────────────

fn draw_mlc_canvas(ui: &mut Ui, state: &mut MlcView) {
    let Some((plan, beam)) = state
        .plan
        .as_ref()
        .and_then(|p| p.beams.get(state.selected_beam).map(|b| (p, b)))
    else {
        ui.label(
            RichText::new("No beam selected.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return;
    };

    let cp_count = beam.control_points.len();
    let cp_idx = state.selected_cp.min(cp_count.saturating_sub(1));
    let cp = &beam.control_points[cp_idx];

    // Jaws: current CP, fall back to first CP that has the data.
    let jaws_x = cp
        .jaws_x_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_x_mm));
    let jaws_y = cp
        .jaws_y_mm
        .or_else(|| beam.control_points.iter().find_map(|c| c.jaws_y_mm));

    // View extent driven by MLC boundaries and jaws.
    let mlc_max = beam
        .mlc
        .as_ref()
        .map(|m| {
            m.leaf_boundaries_mm
                .iter()
                .cloned()
                .fold(0.0f32, |a, b| a.max(b.abs()))
        })
        .unwrap_or(100.0);
    let jaw_max = [
        jaws_x.map(|j| j[0].abs().max(j[1].abs())),
        jaws_y.map(|j| j[0].abs().max(j[1].abs())),
    ]
    .iter()
    .flatten()
    .cloned()
    .fold(0.0f32, f32::max);
    // Farthest a leaf tip reaches, used to frame the view and to size the drawn
    // leaf bodies. Including it keeps the tips on-screen even when no jaw bounds
    // the leaf-travel axis (e.g. ASYMY plans with an X MLC).
    let leaf_travel = max_leaf_travel(beam);
    let base_extent = mlc_max.max(jaw_max).max(leaf_travel).max(50.0) * 1.15;
    let view_extent = (base_extent / state.zoom.max(0.01)).max(1.0);
    // Draw each leaf body back twice its farthest travel, so a leaf that has
    // crossed the midline still spans the whole field. Floored so a fully-closed
    // beam still renders visible leaves.
    let outline_leaf_len = (leaf_travel * 2.0).max(20.0);

    // Collimator angle derived directly from the control point — no volume needed.
    // When the user unchecks the collimator box, the aperture is drawn upright
    // (0°) regardless of the planned angle.
    let coll_deg = if state.apply_collimator {
        cp.collimator_angle_deg
    } else {
        0.0
    };
    let coll_rad = coll_deg.to_radians();
    let cos_c = coll_rad.cos();
    let sin_c = coll_rad.sin();

    let mlc_def = beam.mlc.as_ref();
    let mlc_positions = cp.mlc_leaf_positions_mm.as_deref();

    let rect = ui.available_rect_before_wrap();
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    if rect.width() < 4.0 || rect.height() < 4.0 {
        return;
    }

    let scale = rect.width().min(rect.height()) / (2.0 * view_extent);
    if scale <= 0.0 {
        return;
    }

    painter.rect_filled(rect, 0.0, Color32::from_gray(8));

    let hover_pos = ui
        .input(|i| i.pointer.hover_pos())
        .filter(|p| rect.contains(*p));

    // ── Fluence layer (background) ────────────────────────────────────────────
    // Drawn under the aperture, so the leaves stay readable against it; the
    // transform matches the one `paint_mlc_aperture` builds, so the layers line up.
    let bld = mlc_fluence::BldTransform {
        center: rect.center(),
        scale,
        cos_c,
        sin_c,
    };
    let fluence = state
        .fluence
        .show
        .then_some(state.fluence_cache.as_ref())
        .flatten();
    if let Some(cache) = fluence {
        mlc_fluence::paint_layer(&painter, cache, bld);
    }

    let leaf_style = if fluence.is_some() {
        LeafStyle::Wireframe
    } else {
        LeafStyle::Outline
    };
    let hovered_tooltip = paint_mlc_aperture(
        &painter,
        rect,
        hover_pos,
        jaws_x,
        jaws_y,
        mlc_def,
        mlc_positions,
        // The standalone viewer is the precision view: every leaf is drawn, even
        // one parked for the whole beam, so it agrees with the leaf table beside it.
        None,
        cos_c,
        sin_c,
        scale,
        leaf_style,
        outline_leaf_len,
    );

    // The fluence value under the cursor is appended to the leaf tooltip rather
    // than competing with it — both are wanted at once when reading a map.
    let hovered_tooltip = match (fluence, hover_pos) {
        (Some(cache), Some(pos)) => {
            let (u, v) = bld.screen_to_bld(pos);
            match mlc_fluence::hover_readout(cache, u, v) {
                Some(text) => Some(match hovered_tooltip {
                    Some((p, leaf)) => (p, format!("{leaf}\n{text}")),
                    None => (pos, text),
                }),
                None => hovered_tooltip,
            }
        }
        _ => hovered_tooltip,
    };

    if let Some(cache) = fluence {
        mlc_fluence::paint_color_bar(&painter, rect, cache, cache.norm(&state.fluence));
    }

    // ── Room's-eye linac model (bottom-right) ────────────────────────────────
    // The same badge the MPR viewer's MLC pane draws, and for the same reason:
    // this view is drawn *from the source*, so where the machine and the patient
    // actually are is exactly what it cannot show. The gantry and table angles of
    // the selected control point are in the header above; the room shows them as
    // a picture. It draws nothing when the canvas is too small to carry it.
    if state.orientation_marker.shows_figure() {
        crate::ui::mpr_viewer::linac_room::draw_for_plan(
            &painter,
            rect,
            plan,
            beam,
            cp.gantry_angle_deg,
            cp.patient_support_angle_deg,
        );
    }

    // Beam / control-point details are shown above the canvas in this standalone
    // dialog (see `draw_center`), so no on-canvas info overlay is drawn here. The
    // MPR viewer's MLC pane keeps its own overlay since it has no header strip.

    // ── Hover tooltip ─────────────────────────────────────────────────────────
    if let Some((pos, text)) = hovered_tooltip {
        let galley = painter.layout_no_wrap(text, FontId::proportional(11.0), Color32::WHITE);
        let tl = Pos2::new(
            (pos.x + 14.0).min(rect.max.x - galley.size().x - 10.0),
            (pos.y - galley.size().y - 8.0).max(rect.min.y + 4.0),
        );
        let bg = Rect::from_min_size(tl, galley.size() + Vec2::splat(6.0));
        painter.rect_filled(bg, 3.0, Color32::from_rgba_unmultiplied(20, 20, 20, 220));
        painter.rect_stroke(
            bg,
            3.0,
            Stroke::new(0.5, Color32::from_gray(90)),
            egui::StrokeKind::Outside,
        );
        painter.galley(bg.min + Vec2::splat(3.0), galley, Color32::WHITE);
    }

    // ── Border ────────────────────────────────────────────────────────────────
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, TAB_STROKE),
        egui::StrokeKind::Outside,
    );

    // ── Input: plain scroll = step control point, Ctrl+scroll = zoom ─────────
    let (ctrl_delta, plain_delta) = ui.input(|i| {
        if !response.hovered() {
            return (0.0f32, 0.0f32);
        }
        i.events.iter().fold((0.0, 0.0), |(c, p), e| match e {
            egui::Event::MouseWheel {
                delta, modifiers, ..
            } if modifiers.ctrl => (c + delta.y, p),
            egui::Event::MouseWheel {
                delta, modifiers, ..
            } if !modifiers.ctrl => (c, p + delta.y),
            _ => (c, p),
        })
    });
    if plain_delta != 0.0 && cp_count > 1 {
        let step = if plain_delta > 0.0 { -1i32 } else { 1i32 };
        let next = (state.selected_cp as i32 + step).clamp(0, (cp_count as i32) - 1) as usize;
        state.selected_cp = next;
        ui.ctx().request_repaint();
    }
    if ctrl_delta != 0.0 {
        state.zoom = crate::ui::zoom::zoom_by_scroll(state.zoom, ctrl_delta.signum());
        ui.ctx().request_repaint();
    }
}

// ── Shared aperture painting primitive ───────────────────────────────────────
// Draws jaws, MLC leaves, and isocenter crosshair.
// Returns a tooltip (screen position, text) when a leaf is hovered.

/// How the MLC leaves are rendered.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeafStyle {
    /// Each leaf fades from opaque at the aperture tip to transparent at its far
    /// end. Used in the MPR overlay so the leaves don't obscure the image behind.
    Gradient,
    /// Each leaf is drawn as a hard outline. Used in the standalone viewer where
    /// precise leaf borders matter more than seeing through them.
    Outline,
    /// As `Outline`, but with no fill at all — for drawing over the fluence layer,
    /// where even the faint `Outline` shade would tint the map underneath.
    Wireframe,
}

/// `outline_leaf_len` is the length each leaf body is drawn back from its tip in
/// the `Outline` style (BLD mm); it is ignored by `Gradient`. Callers size it
/// from the beam's leaf travel (see `max_leaf_travel`) so a leaf that has crossed
/// the midline still spans the field.
///
/// `visible_leaves` holds one flag per entry of `mlc_positions`; a leaf whose
/// flag is false is neither drawn nor hoverable. `None` draws them all — see
/// [`RtPlanBeam::moving_leaves`], which is what callers filter by.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_mlc_aperture(
    painter: &egui::Painter,
    rect: egui::Rect,
    hover_pos: Option<egui::Pos2>,
    jaws_x: Option<[f32; 2]>,
    jaws_y: Option<[f32; 2]>,
    mlc_def: Option<&RtMlcDefinition>,
    mlc_positions: Option<&[f32]>,
    visible_leaves: Option<&[bool]>,
    cos_c: f32,
    sin_c: f32,
    scale: f32,
    style: LeafStyle,
    outline_leaf_len: f32,
) -> Option<(egui::Pos2, String)> {
    let cx = rect.center().x;
    let cy = rect.center().y;

    let to_screen =
        move |u_mm: f32, v_mm: f32| -> Pos2 { Pos2::new(cx + u_mm * scale, cy - v_mm * scale) };
    let to_screen_bld = move |u_bld: f32, v_bld: f32| -> Pos2 {
        to_screen(u_bld * cos_c - v_bld * sin_c, u_bld * sin_c + v_bld * cos_c)
    };
    let from_screen =
        move |pos: Pos2| -> (f32, f32) { ((pos.x - cx) / scale, -(pos.y - cy) / scale) };
    let hover_uv_bld = hover_pos
        .map(from_screen)
        .map(|(hu, hv)| (hu * cos_c + hv * sin_c, -hu * sin_c + hv * cos_c));

    // ── Jaws ─────────────────────────────────────────────────────────────────
    // Each jaw pair is drawn as the two field edges it defines, so plans that
    // carry only one jaw axis (e.g. ASYMY: Y jaws only) still show their field
    // boundary. When both pairs are present the four edges meet as a rectangle.
    {
        let jaw_stroke = Stroke::new(2.0, Color32::from_rgb(255, 200, 80));
        // Span guaranteed to cross the whole visible canvas; overshoot is clipped.
        let span = rect.size().length() / scale;
        if let Some(jx) = jaws_x {
            let (v0, v1) = jaws_y.map_or((-span, span), |jy| (jy[0], jy[1]));
            for x in jx {
                painter.line_segment([to_screen_bld(x, v0), to_screen_bld(x, v1)], jaw_stroke);
            }
        }
        if let Some(jy) = jaws_y {
            let (u0, u1) = jaws_x.map_or((-span, span), |jx| (jx[0], jx[1]));
            for y in jy {
                painter.line_segment([to_screen_bld(u0, y), to_screen_bld(u1, y)], jaw_stroke);
            }
        }
    }

    // ── MLC leaves ────────────────────────────────────────────────────────────
    let mut hovered_tooltip: Option<(Pos2, String)> = None;

    if let (Some(mlc), Some(positions)) = (mlc_def, mlc_positions) {
        let pairs = (positions.len() / 2).min(mlc.leaf_boundaries_mm.len().saturating_sub(1));
        let is_mlcy = mlc.device_type == "MLCY";

        let leaf_fill = Color32::from_rgba_unmultiplied(20, 90, 20, 200);
        let leaf_fill_hovered = Color32::from_rgba_unmultiplied(35, 135, 35, 230);
        let leaf_stroke_hovered = Stroke::new(1.5, Color32::from_rgb(120, 230, 120));
        // Hard-outline colors for the precision view: a light green shade behind
        // a brighter green border.
        let outline_stroke = Stroke::new(1.0, Color32::from_rgb(60, 190, 60));
        let outline_stroke_hovered = Stroke::new(1.75, Color32::from_rgb(140, 240, 140));
        let outline_fill = Color32::from_rgba_unmultiplied(130, 230, 130, 40);
        let outline_fill_hovered = Color32::from_rgba_unmultiplied(150, 240, 150, 70);
        let max_opening = (0..pairs)
            .filter(|&i| i + pairs < positions.len())
            .map(|i| positions[i + pairs] - positions[i])
            .fold(0.0_f32, f32::max)
            .max(0.0);
        let grad_len = (max_opening * 0.5).clamp(15.0, 80.0);

        for leaf_idx in 0..pairs {
            let bank_b_idx = leaf_idx + pairs;
            if bank_b_idx >= positions.len() || leaf_idx + 1 >= mlc.leaf_boundaries_mm.len() {
                break;
            }

            let b0 = mlc.leaf_boundaries_mm[leaf_idx];
            let b1 = mlc.leaf_boundaries_mm[leaf_idx + 1];
            let pos_a = positions[leaf_idx];
            let pos_b = positions[bank_b_idx];

            // A leaf the caller filtered out is skipped whole — not drawn, and
            // not hoverable either, so nothing invisible reports a position.
            let show_a = visible_leaves.is_none_or(|v| *v.get(leaf_idx).unwrap_or(&true));
            let show_b = visible_leaves.is_none_or(|v| *v.get(bank_b_idx).unwrap_or(&true));

            let hovered_a = show_a
                && hover_uv_bld
                    .map(|(hu, hv)| {
                        if is_mlcy {
                            hu >= b0 && hu <= b1 && hv <= pos_a
                        } else {
                            hv >= b0 && hv <= b1 && hu <= pos_a
                        }
                    })
                    .unwrap_or(false);
            let hovered_b = show_b
                && hover_uv_bld
                    .map(|(hu, hv)| {
                        if is_mlcy {
                            hu >= b0 && hu <= b1 && hv >= pos_b
                        } else {
                            hv >= b0 && hv <= b1 && hu >= pos_b
                        }
                    })
                    .unwrap_or(false);

            // Bank A: leaf body runs from its far end up to the aperture tip.
            if show_a {
                match style {
                    // Gradient mesh: transparent at far end, opaque at aperture tip.
                    LeafStyle::Gradient => {
                        let (ax0, ay0, ax1, ay1) = if is_mlcy {
                            (b0, pos_a - grad_len, b1, pos_a)
                        } else {
                            (pos_a - grad_len, b0, pos_a, b1)
                        };
                        let fill = if hovered_a {
                            leaf_fill_hovered
                        } else {
                            leaf_fill
                        };
                        let (c00, c10, c01, c11) = if is_mlcy {
                            (Color32::TRANSPARENT, Color32::TRANSPARENT, fill, fill)
                        } else {
                            (Color32::TRANSPARENT, fill, Color32::TRANSPARENT, fill)
                        };
                        let mut m = egui::Mesh::default();
                        m.colored_vertex(to_screen_bld(ax0, ay0), c00);
                        m.colored_vertex(to_screen_bld(ax1, ay0), c10);
                        m.colored_vertex(to_screen_bld(ax0, ay1), c01);
                        m.colored_vertex(to_screen_bld(ax1, ay1), c11);
                        m.indices.extend_from_slice(&[0, 1, 2, 1, 3, 2]);
                        painter.add(egui::Shape::Mesh(Arc::new(m)));
                        if hovered_a {
                            let (e0, e1) = if is_mlcy {
                                ((b0, pos_a), (b1, pos_a))
                            } else {
                                ((pos_a, b0), (pos_a, b1))
                            };
                            painter.line_segment(
                                [to_screen_bld(e0.0, e0.1), to_screen_bld(e1.0, e1.1)],
                                leaf_stroke_hovered,
                            );
                        }
                    }
                    // Light green shade with a border, open at the far end.
                    LeafStyle::Outline | LeafStyle::Wireframe => {
                        let stroke = if hovered_a {
                            outline_stroke_hovered
                        } else {
                            outline_stroke
                        };
                        let fill = match (style, hovered_a) {
                            (LeafStyle::Wireframe, false) => Color32::TRANSPARENT,
                            (_, true) => outline_fill_hovered,
                            _ => outline_fill,
                        };
                        let (tip, far) = (pos_a, pos_a - outline_leaf_len);
                        let pts = if is_mlcy {
                            vec![
                                to_screen_bld(b0, far),
                                to_screen_bld(b0, tip),
                                to_screen_bld(b1, tip),
                                to_screen_bld(b1, far),
                            ]
                        } else {
                            vec![
                                to_screen_bld(far, b0),
                                to_screen_bld(tip, b0),
                                to_screen_bld(tip, b1),
                                to_screen_bld(far, b1),
                            ]
                        };
                        if fill != Color32::TRANSPARENT {
                            painter.add(egui::Shape::convex_polygon(
                                pts.clone(),
                                fill,
                                Stroke::NONE,
                            ));
                        }
                        painter.add(egui::epaint::PathShape::line(pts, stroke));
                    }
                }
            }

            // Bank B: leaf body runs from the aperture tip to its far end.
            if show_b {
                match style {
                    // Gradient mesh: opaque at aperture tip, transparent at far end.
                    LeafStyle::Gradient => {
                        let (bx0, by0, bx1, by1) = if is_mlcy {
                            (b0, pos_b, b1, pos_b + grad_len)
                        } else {
                            (pos_b, b0, pos_b + grad_len, b1)
                        };
                        let fill = if hovered_b {
                            leaf_fill_hovered
                        } else {
                            leaf_fill
                        };
                        let (c00, c10, c01, c11) = if is_mlcy {
                            (fill, fill, Color32::TRANSPARENT, Color32::TRANSPARENT)
                        } else {
                            (fill, Color32::TRANSPARENT, fill, Color32::TRANSPARENT)
                        };
                        let mut m = egui::Mesh::default();
                        m.colored_vertex(to_screen_bld(bx0, by0), c00);
                        m.colored_vertex(to_screen_bld(bx1, by0), c10);
                        m.colored_vertex(to_screen_bld(bx0, by1), c01);
                        m.colored_vertex(to_screen_bld(bx1, by1), c11);
                        m.indices.extend_from_slice(&[0, 1, 2, 1, 3, 2]);
                        painter.add(egui::Shape::Mesh(Arc::new(m)));
                        if hovered_b {
                            let (e0, e1) = if is_mlcy {
                                ((b0, pos_b), (b1, pos_b))
                            } else {
                                ((pos_b, b0), (pos_b, b1))
                            };
                            painter.line_segment(
                                [to_screen_bld(e0.0, e0.1), to_screen_bld(e1.0, e1.1)],
                                leaf_stroke_hovered,
                            );
                        }
                    }
                    // Light green shade with a border, open at the far end.
                    LeafStyle::Outline | LeafStyle::Wireframe => {
                        let stroke = if hovered_b {
                            outline_stroke_hovered
                        } else {
                            outline_stroke
                        };
                        let fill = match (style, hovered_b) {
                            (LeafStyle::Wireframe, false) => Color32::TRANSPARENT,
                            (_, true) => outline_fill_hovered,
                            _ => outline_fill,
                        };
                        let (tip, far) = (pos_b, pos_b + outline_leaf_len);
                        let pts = if is_mlcy {
                            vec![
                                to_screen_bld(b0, far),
                                to_screen_bld(b0, tip),
                                to_screen_bld(b1, tip),
                                to_screen_bld(b1, far),
                            ]
                        } else {
                            vec![
                                to_screen_bld(far, b0),
                                to_screen_bld(tip, b0),
                                to_screen_bld(tip, b1),
                                to_screen_bld(far, b1),
                            ]
                        };
                        if fill != Color32::TRANSPARENT {
                            painter.add(egui::Shape::convex_polygon(
                                pts.clone(),
                                fill,
                                Stroke::NONE,
                            ));
                        }
                        painter.add(egui::epaint::PathShape::line(pts, stroke));
                    }
                }
            }

            if hovered_a && hovered_tooltip.is_none() {
                if let Some(pos) = hover_pos {
                    hovered_tooltip = Some((
                        pos,
                        format!("Leaf {} Bank A: {:.1} mm", leaf_idx + 1, pos_a),
                    ));
                }
            } else if hovered_b
                && hovered_tooltip.is_none()
                && let Some(pos) = hover_pos
            {
                hovered_tooltip = Some((
                    pos,
                    format!("Leaf {} Bank B: {:.1} mm", leaf_idx + 1, pos_b),
                ));
            }
        }
    }

    // ── Isocenter crosshair ───────────────────────────────────────────────────
    {
        let iso_s = to_screen(0.0, 0.0);
        let arm_px = rect.width().min(rect.height()) * 0.06;
        let gap_px = 7.0_f32;
        let ch = Stroke::new(1.5, Color32::from_rgb(255, 220, 0));
        painter.line_segment(
            [
                Pos2::new(iso_s.x - arm_px, iso_s.y),
                Pos2::new(iso_s.x - gap_px, iso_s.y),
            ],
            ch,
        );
        painter.line_segment(
            [
                Pos2::new(iso_s.x + gap_px, iso_s.y),
                Pos2::new(iso_s.x + arm_px, iso_s.y),
            ],
            ch,
        );
        painter.line_segment(
            [
                Pos2::new(iso_s.x, iso_s.y - arm_px),
                Pos2::new(iso_s.x, iso_s.y - gap_px),
            ],
            ch,
        );
        painter.line_segment(
            [
                Pos2::new(iso_s.x, iso_s.y + gap_px),
                Pos2::new(iso_s.x, iso_s.y + arm_px),
            ],
            ch,
        );
    }

    hovered_tooltip
}
