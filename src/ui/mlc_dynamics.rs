//! The beam-dynamics graph of the standalone MLC viewer.
//!
//! Up to four panels stacked on one shared x axis — the gantry angle the
//! control points carry — showing what the beam does *between* its control
//! points: the meterset of each segment, MU per degree, the fastest leaf of each
//! MLC layer, and the gantry's own speed. Every value is a segment quantity and
//! is drawn as a step spanning that segment, never as a line through the control
//! points; see [`crate::model::mlc_dynamics`], which derives all of it. The
//! gantry °/s panel adds a modelled acceleration-limited curve over its steps.
//!
//! The one modelling assumption lives here rather than in the model: a plan
//! carries no time, so every per-second figure follows from a dose rate the user
//! sets. It is applied at draw time, so changing it invalidates no cache.

use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};

use crate::model::{
    BeamDynamics, MetersetSource, MetersetUnit, RtPlanBeam, SegmentMeterset, beam_dynamics,
};
use crate::ui::mlc_view::{TEXT_PRIMARY, TEXT_SECONDARY, layer_color};

const BG: Color32 = Color32::from_rgb(20, 20, 20);
const GRID: Color32 = Color32::from_rgb(48, 48, 48);
const AXIS: Color32 = Color32::from_rgb(140, 140, 140);
const FRAME: Color32 = Color32::from_rgb(96, 96, 96);
const WARN: Color32 = Color32::from_rgb(230, 180, 90);
/// Meterset and MU/° — one family, the derived one lighter.
const METERSET_COLOR: Color32 = Color32::from_rgb(226, 168, 76);
const MU_PER_DEG_COLOR: Color32 = Color32::from_rgb(240, 208, 150);
const GANTRY_COLOR: Color32 = Color32::from_rgb(150, 178, 210);

/// One rotation per minute — what a C-arm linac does. Nominal, not a
/// commissioned value for any particular machine.
const NOMINAL_GANTRY_DEG_S: f32 = 6.0;
/// A second, faster reference, 2.5 rotations per minute. Equally nominal.
const FAST_GANTRY_DEG_S: f32 = 15.0;
/// The conventional flattened-beam maximum. FFF beams run far higher, which is
/// why this is a field and not a constant in the arithmetic.
const DEFAULT_DOSE_RATE: f32 = 600.0;
/// Gantry acceleration for the modelled speed curve. A linac gets its gantry up
/// to speed quickly, so this is steep; nominal, not a commissioned value.
const DEFAULT_GANTRY_ACCEL: f32 = 10.0;

/// What the gantry panel plots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GantryUnit {
    /// Degrees of rotation per segment — assumption-free, and really a statement
    /// about how finely the arc is sampled.
    PerSegment,
    /// Degrees per second, derived from the assumed dose rate.
    PerSecond,
}

/// Which panels are drawn, and the one modelling assumption. Cheap to copy and
/// compare, like `FluenceSettings`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DynamicsSettings {
    pub open: bool,
    pub show_meterset: bool,
    pub show_mu_per_deg: bool,
    pub show_leaf_speed: bool,
    pub show_gantry: bool,
    pub gantry_unit: GantryUnit,
    /// Assumed dose rate, MU/min.
    pub dose_rate: f32,
    /// Dashed nominal 6 and 15 °/s lines on the gantry panel. The leaf-speed equivalent
    /// is deliberately absent: that figure spans 25–65 mm/s across MLC models,
    /// so a single nominal line would assert more than it knows.
    pub gantry_limit_line: bool,
    /// Draw the °/s gantry speed as a continuous acceleration-limited curve
    /// over the (faint) segment steps.
    pub gantry_curve: bool,
    /// Acceleration of that curve, °/s².
    pub gantry_accel: f32,
}

impl Default for DynamicsSettings {
    fn default() -> Self {
        Self {
            open: false,
            show_meterset: true,
            show_mu_per_deg: true,
            show_leaf_speed: true,
            show_gantry: true,
            gantry_unit: GantryUnit::PerSecond,
            dose_rate: DEFAULT_DOSE_RATE,
            gantry_limit_line: true,
            gantry_curve: true,
            gantry_accel: DEFAULT_GANTRY_ACCEL,
        }
    }
}

/// The derived dynamics of one beam. Keyed by beam index, like the fluence and
/// meterset caches beside it.
pub struct DynamicsCache {
    beam: usize,
    data: BeamDynamics,
}

/// Brings the cache in line with the selected beam.
///
/// `ms` must be the beam's own [`RtPlanBeam::segment_meterset`] — passed in so
/// that its fallback ladder, and the warning it logs for a plan without usable
/// weights, stay a once-per-beam event.
pub fn ensure(
    cache: &mut Option<DynamicsCache>,
    beam_idx: usize,
    beam: &RtPlanBeam,
    ms: &SegmentMeterset,
) {
    if cache.as_ref().is_some_and(|c| c.beam == beam_idx) {
        return;
    }
    *cache = beam_dynamics(beam, ms).map(|data| DynamicsCache {
        beam: beam_idx,
        data,
    });
}

/// The graph, in its own window so the viewer's centre pane keeps its width.
/// Call once per frame at context level, alongside the viewer window.
///
/// Returns a control point to select when a segment was clicked; the caller
/// applies it after this returns, per the repo's deferred-changes rule.
pub fn window(
    ctx: &egui::Context,
    s: &mut DynamicsSettings,
    cache: Option<&DynamicsCache>,
    layer_labels: &[String],
    selected_cp: usize,
) -> Option<usize> {
    if !s.open {
        return None;
    }
    let before = *s;
    let mut open = s.open;
    let mut clicked = None;

    egui::Window::new("Beam dynamics")
        .id(egui::Id::unique("mlc_dynamics"))
        .open(&mut open)
        .resizable(true)
        .default_size([660.0, 620.0])
        .show(ctx, |ui| {
            clicked = body(ui, s, cache, layer_labels, selected_cp);
        });

    s.open = open;
    if before != *s {
        ctx.request_repaint();
    }
    clicked
}

fn body(
    ui: &mut Ui,
    s: &mut DynamicsSettings,
    cache: Option<&DynamicsCache>,
    layer_labels: &[String],
    selected_cp: usize,
) -> Option<usize> {
    let Some(d) = cache.map(|c| &c.data).filter(|d| !d.is_empty()) else {
        ui.label(
            RichText::new("This beam has a single control point, so there is no segment to plot.")
                .small()
                .italics()
                .color(TEXT_SECONDARY),
        );
        return None;
    };

    options_row(ui, s, d);
    ui.label(RichText::new(summary(s, d)).small().color(TEXT_PRIMARY));
    ui.add_space(2.0);

    let notes = notes(s, d);
    let panels = build_panels(s, d, layer_labels);

    // Lay the notes out first so the plot can take exactly the rest. Measured
    // rather than estimated, and wrapped to the width already available, so a
    // long note can never be what decides the window's width.
    let rest = ui.available_rect_before_wrap();
    if rest.width() < 120.0 || rest.height() < 80.0 {
        return None;
    }
    let note_font = FontId::proportional(11.0);
    let galleys: Vec<_> = notes
        .iter()
        .map(|n| {
            ui.painter().layout(
                format!("⚠ {n}"),
                note_font.clone(),
                WARN,
                rest.width() - 4.0,
            )
        })
        .collect();
    let notes_h: f32 = galleys.iter().map(|g| g.size().y + 2.0).sum();

    let plot_rect = Rect::from_min_size(
        rest.min,
        Vec2::new(rest.width(), (rest.height() - notes_h).max(60.0)),
    );
    let clicked = draw_plot(ui, plot_rect, &panels, d, s, layer_labels, selected_cp);

    let mut y = plot_rect.max.y + 2.0;
    for g in galleys {
        let h = g.size().y;
        ui.painter().galley(Pos2::new(rest.left(), y), g, WARN);
        y += h + 2.0;
    }
    // Only the note strip: the plot rect is already claimed, and laying a
    // hover-sense rect back over it would put a second widget on top of the one
    // the clicks are read from.
    ui.allocate_rect(
        Rect::from_min_max(Pos2::new(rest.left(), plot_rect.max.y), rest.max),
        Sense::hover(),
    );
    clicked
}

// ── Controls ─────────────────────────────────────────────────────────────────

fn options_row(ui: &mut Ui, s: &mut DynamicsSettings, d: &BeamDynamics) {
    let has_mu = d.unit == MetersetUnit::MU;
    let per_deg_label = match d.unit {
        MetersetUnit::Absolute(_) => format!("{}/°", d.unit.label()),
        MetersetUnit::FractionOfBeam => "MU/°".to_owned(),
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Panels").small().color(TEXT_SECONDARY));
        ui.checkbox(&mut s.show_meterset, RichText::new("Meterset").small());
        ui.checkbox(&mut s.show_mu_per_deg, RichText::new(per_deg_label).small());
        ui.checkbox(&mut s.show_leaf_speed, RichText::new("Leaf speed").small());
        ui.checkbox(&mut s.show_gantry, RichText::new("Gantry").small());

        ui.add_space(8.0);
        ui.label(RichText::new("|").small().color(FRAME));
        ui.add_space(8.0);

        ui.label(RichText::new("Gantry in").small().color(TEXT_SECONDARY));
        ui.selectable_value(
            &mut s.gantry_unit,
            GantryUnit::PerSegment,
            RichText::new("°/seg").small(),
        )
        .on_hover_text(
            "Degrees of rotation between the two control points — what the plan states.",
        );
        let per_s = ui
            .add_enabled_ui(has_mu, |ui| {
                ui.selectable_value(
                    &mut s.gantry_unit,
                    GantryUnit::PerSecond,
                    RichText::new("°/s").small(),
                )
            })
            .inner;
        if has_mu {
            per_s.on_hover_text(
                "Derived from the assumed dose rate: the fastest the gantry would \
                 have to turn if the segment ran at that rate.",
            );
        } else if d.unit == MetersetUnit::FractionOfBeam {
            per_s.on_hover_text(
                "The plan carries no BeamMeterset, so its meterset is a fraction of \
                 the beam and converts to no time at all.",
            );
        } else {
            per_s.on_hover_text(format!(
                "This beam's meterset is in {}, not MU, so an assumed MU/min dose \
                 rate does not convert it to time.",
                d.unit.label()
            ));
        }

        ui.add_space(8.0);
        ui.label(RichText::new("Dose rate").small().color(TEXT_SECONDARY));
        ui.add_enabled_ui(has_mu, |ui| {
            ui.scope(|ui| {
                ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
                ui.style_mut().drag_value_text_style = egui::TextStyle::Small;
                ui.add(
                    egui::DragValue::new(&mut s.dose_rate)
                        .speed(10.0)
                        .max_decimals(0)
                        .range(1.0..=5000.0)
                        .suffix(" MU/min"),
                )
                .on_hover_text(
                    "Assumed maximum dose rate. 600 MU/min is conventional for a \
                     flattened beam; FFF beams run 1400–2400. Everything per second \
                     is derived from this and is a bound, not a delivery time the \
                     plan states.",
                );
            });
        });

        if s.gantry_unit == GantryUnit::PerSecond && has_mu {
            ui.checkbox(
                &mut s.gantry_limit_line,
                RichText::new("6/15 °/s lines").small(),
            )
            .on_hover_text(
                "Nominal 6 °/s (one rotation per minute) and 15 °/s reference \
                 lines, drawn dashed. Not commissioned values for any \
                 particular machine.",
            );
            ui.checkbox(&mut s.gantry_curve, RichText::new("Accel. curve").small())
                .on_hover_text(
                    "Draw the gantry speed as a continuous curve: the gantry cannot \
                     jump between speeds, so it ramps at the given acceleration, \
                     centred on each control point. Each segment runs at its own \
                     mean (drawn faint); the ramps never overshoot it.",
                );
            ui.add_enabled_ui(s.gantry_curve, |ui| {
                ui.scope(|ui| {
                    ui.style_mut().visuals.override_text_color = Some(Color32::BLACK);
                    ui.style_mut().drag_value_text_style = egui::TextStyle::Small;
                    ui.add(
                        egui::DragValue::new(&mut s.gantry_accel)
                            .speed(0.5)
                            .max_decimals(1)
                            .range(0.5..=200.0)
                            .suffix(" °/s²"),
                    )
                    .on_hover_text(
                        "Assumed gantry acceleration. A linac gets up to speed \
                         quickly; a segment too short to fit its ramps at this \
                         rate ramps harder, so a ramp never spans more than \
                         half a segment.",
                    );
                });
            });
        }
    });
}

/// The one-line beam summary under the controls.
fn summary(s: &DynamicsSettings, d: &BeamDynamics) -> String {
    let (dec, unit) = meterset_unit(d);
    let mut parts = vec![format!("{} {unit}", d.unit.format(d.total_meterset, dec))];
    if d.rotates {
        let span: f32 = d.segments.iter().map(|g| g.sweep_deg.abs()).sum();
        parts.push(format!("{span:.0}° travelled"));
        parts.push(format!(
            "peak {} {unit}/°",
            d.unit.format(d.max_mu_per_deg, dec)
        ));
    }
    if let Some((l, v)) = d
        .max_speed_per_layer
        .iter()
        .enumerate()
        .filter(|(_, v)| **v > 0.0)
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
    {
        let per = if d.rotates { "mm/°" } else { "mm/seg" };
        let which = if d.layers > 1 {
            format!(" (layer {})", l + 1)
        } else {
            String::new()
        };
        parts.push(format!("fastest leaf {v:.2} {per}{which}"));
    }
    if let Some(sec) = d.min_beam_seconds(s.dose_rate) {
        parts.push(format!("≥ {sec:.0} s at {:.0} MU/min", s.dose_rate));
    }
    parts.join("  ·  ")
}

/// Decimals and label for the meterset unit — see [`MetersetUnit::decimals`].
fn meterset_unit(d: &BeamDynamics) -> (usize, &'static str) {
    (d.unit.decimals(), d.unit.label())
}

/// Anything that makes a number mean something other than what its axis says.
fn notes(s: &DynamicsSettings, d: &BeamDynamics) -> Vec<String> {
    let mut v = Vec::new();
    match d.source {
        MetersetSource::MetersetWeight => {}
        MetersetSource::DoseReferenceCoefficient => v.push(
            "no cumulative meterset weights: weighted by the dose reference \
             coefficient instead"
                .to_owned(),
        ),
        MetersetSource::Uniform => v.push(
            "no meterset weights in the plan: every segment is assumed to carry an \
             equal share, so the meterset and MU/° curves are flat by construction \
             rather than by delivery"
                .to_owned(),
        ),
    }
    if d.unit == MetersetUnit::FractionOfBeam {
        v.push("no BeamMeterset: values are fractions of the beam, not MU".to_owned());
    }
    if d.stationary_segments > 0 {
        v.push(format!(
            "{} segment(s) hold the gantry still: every per-degree value is \
             undefined there and the curves break",
            d.stationary_segments
        ));
    }
    if d.incomparable_segments > 0 {
        v.push(format!(
            "{} segment(s) carry no comparable leaf positions (missing, or a \
             differing leaf count): no speed is reported for them",
            d.incomparable_segments
        ));
    }
    if reverses(d) {
        v.push(
            "the gantry reverses during this beam, so the plot retraces part of \
             the angle axis"
                .to_owned(),
        );
    }
    if s.show_leaf_speed && d.layers > 0 && d.rotates {
        v.push(
            "mm/° is the gantry-normalised leaf travel the plan demands, not a \
             machine speed limit — a real limit is in mm/s"
                .to_owned(),
        );
    }
    if s.gantry_unit == GantryUnit::PerSecond && d.unit == MetersetUnit::MU {
        v.push(format!(
            "every per-second figure assumes {:.0} MU/min throughout: it is the \
             fastest the axis would have to move, not a delivery time the plan states",
            s.dose_rate
        ));
    }
    v
}

/// True when the gantry changes direction somewhere in the beam.
fn reverses(d: &BeamDynamics) -> bool {
    let mut sign = 0i8;
    for g in &d.segments {
        if g.sweep_deg.abs() <= 1e-3 {
            continue;
        }
        let s = if g.sweep_deg > 0.0 { 1 } else { -1 };
        if sign != 0 && s != sign {
            return true;
        }
        sign = s;
    }
    false
}

// ── Panels ───────────────────────────────────────────────────────────────────

struct Series {
    color: Color32,
    /// Legend label; empty for a single-series panel.
    label: String,
    /// One entry per segment; `None` where the quantity is undefined there.
    vals: Vec<Option<f32>>,
    /// A modelled continuous curve, `(data x, value)` polylines. When present
    /// it is the series' main line and `vals` are drawn faint beneath it.
    curve: Vec<Vec<(f32, f32)>>,
}

struct Panel {
    title: String,
    series: Vec<Series>,
    max: f32,
    /// Fill the step down to the baseline — the meterset is a quantity, the
    /// others are rates.
    filled: bool,
    /// Why this panel has nothing to show. Drawn as a caption inside its frame
    /// rather than dropping the panel: one that vanishes reads as a bug.
    unavailable: Option<String>,
    /// Dashed nominal reference lines, with their labels.
    limits: Vec<(f32, String)>,
}

fn build_panels(s: &DynamicsSettings, d: &BeamDynamics, layer_labels: &[String]) -> Vec<Panel> {
    let (_, unit) = meterset_unit(d);
    let mut out = Vec::new();

    if s.show_meterset {
        out.push(Panel {
            title: format!("Meterset per segment · {unit}"),
            series: vec![Series {
                color: METERSET_COLOR,
                label: String::new(),
                vals: d.segments.iter().map(|g| Some(g.meterset)).collect(),
                curve: Vec::new(),
            }],
            max: d.max_meterset,
            filled: true,
            unavailable: None,
            limits: Vec::new(),
        });
    }

    if s.show_mu_per_deg {
        out.push(Panel {
            title: format!("Meterset per degree · {unit}/°"),
            series: vec![Series {
                color: MU_PER_DEG_COLOR,
                label: String::new(),
                vals: d.segments.iter().map(|g| g.mu_per_deg).collect(),
                curve: Vec::new(),
            }],
            max: d.max_mu_per_deg,
            filled: false,
            unavailable: (!d.rotates).then(|| {
                "The gantry does not move: the whole beam is delivered at one angle.".to_owned()
            }),
            limits: Vec::new(),
        });
    }

    if s.show_leaf_speed {
        let per = if d.rotates { "mm/°" } else { "mm/seg" };
        let series = (0..d.layers)
            .map(|l| Series {
                color: layer_color(l),
                label: if d.layers > 1 {
                    layer_labels
                        .get(l)
                        .cloned()
                        .unwrap_or_else(|| format!("L{}", l + 1))
                } else {
                    String::new()
                },
                vals: d
                    .segments
                    .iter()
                    .map(|g| match g.fastest.get(l) {
                        Some(Some(f)) => Some(f.speed),
                        _ if g.leaves_still.get(l) == Some(&true) => Some(0.0),
                        _ => None,
                    })
                    .collect(),
                curve: Vec::new(),
            })
            .collect();
        out.push(Panel {
            title: format!("Fastest leaf · {per}"),
            series,
            max: d.max_speed_per_layer.iter().fold(0.0_f32, |a, &b| a.max(b)),
            filled: false,
            unavailable: (d.layers == 0).then(|| "This beam has no MLC.".to_owned()),
            limits: Vec::new(),
        });
    }

    if s.show_gantry {
        let per_second = s.gantry_unit == GantryUnit::PerSecond && d.unit == MetersetUnit::MU;
        let vals: Vec<Option<f32>> = if per_second {
            (0..d.segments.len())
                .map(|i| d.gantry_deg_per_s(i, s.dose_rate))
                .collect()
        } else {
            d.segments.iter().map(|g| Some(g.sweep_deg.abs())).collect()
        };
        let curve = if per_second && s.gantry_curve {
            d.gantry_speed_profile(s.dose_rate, s.gantry_accel)
        } else {
            Vec::new()
        };
        let max = vals
            .iter()
            .flatten()
            .chain(curve.iter().flatten().map(|(_, v)| v))
            .fold(0.0_f32, |a, &b| a.max(b))
            .max(if per_second && s.gantry_limit_line {
                FAST_GANTRY_DEG_S
            } else {
                0.0
            });
        out.push(Panel {
            title: format!(
                "Gantry speed · {}",
                if per_second { "°/s" } else { "°/seg" }
            ),
            series: vec![Series {
                color: GANTRY_COLOR,
                label: String::new(),
                vals,
                curve,
            }],
            max,
            filled: false,
            unavailable: (!d.rotates).then(|| "The gantry does not move.".to_owned()),
            limits: if per_second && s.gantry_limit_line {
                vec![
                    (NOMINAL_GANTRY_DEG_S, "nominal 6 °/s".to_owned()),
                    (FAST_GANTRY_DEG_S, "15 °/s".to_owned()),
                ]
            } else {
                Vec::new()
            },
        });
    }

    out
}

// ── Plot ─────────────────────────────────────────────────────────────────────

/// Maps a data x — an unwrapped gantry angle, or a control-point index for a
/// beam that does not rotate — onto the shared screen axis.
#[derive(Clone, Copy)]
struct PlotX {
    left: f32,
    width: f32,
    lo: f32,
    hi: f32,
    /// The beam runs from a higher angle to a lower one. The axis is flipped so
    /// that plan order always reads left to right; the tick labels then descend,
    /// which is the honest way round.
    flip: bool,
    /// The x axis is the control-point index, not an angle.
    index_axis: bool,
}

impl PlotX {
    fn x(&self, v: f32) -> f32 {
        let t = (v - self.lo) / (self.hi - self.lo);
        let t = if self.flip { 1.0 - t } else { t };
        self.left + t * self.width
    }
}

const MARGIN_L: f32 = 52.0;
const MARGIN_R: f32 = 10.0;
const X_LABEL_H: f32 = 18.0;

#[allow(clippy::too_many_arguments)]
fn draw_plot(
    ui: &mut Ui,
    rect: Rect,
    panels: &[Panel],
    d: &BeamDynamics,
    s: &DynamicsSettings,
    layer_labels: &[String],
    selected_cp: usize,
) -> Option<usize> {
    let response = ui.allocate_rect(rect, Sense::click());
    let painter = ui.painter_at(rect);
    if panels.is_empty() {
        painter.rect_filled(rect, 0.0, BG);
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "No panels selected.",
            FontId::proportional(12.0),
            TEXT_SECONDARY,
        );
        frame(&painter, rect);
        return None;
    }

    // Shared x axis. `deg` is unwrapped, so an arc crossing 0/360 is continuous;
    // a beam that does not rotate has no angle axis at all and is indexed.
    let n = d.segments.len();
    let px = if d.rotates {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for g in &d.segments {
            lo = lo.min(g.deg_from).min(g.deg_to);
            hi = hi.max(g.deg_from).max(g.deg_to);
        }
        if !(hi - lo).is_finite() || hi - lo <= 1e-6 {
            hi = lo + 1.0;
        }
        let first = d.segments[0].deg_from;
        let last = d.segments[n - 1].deg_to;
        PlotX {
            left: rect.left() + MARGIN_L,
            width: (rect.width() - MARGIN_L - MARGIN_R).max(1.0),
            lo,
            hi,
            flip: last < first,
            index_axis: false,
        }
    } else {
        PlotX {
            left: rect.left() + MARGIN_L,
            width: (rect.width() - MARGIN_L - MARGIN_R).max(1.0),
            lo: 0.0,
            hi: n as f32,
            flip: false,
            index_axis: true,
        }
    };

    // Screen span of every segment, shared by the drawing and the hover test.
    let spans: Vec<(f32, f32)> = d
        .segments
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let (a, b) = if px.index_axis {
                (px.x(i as f32), px.x(i as f32 + 1.0))
            } else {
                (px.x(g.deg_from), px.x(g.deg_to))
            };
            (a.min(b), a.max(b))
        })
        .collect();

    let x_ticks = x_ticks(&px);
    let selected_x = cp_x(&px, d, selected_cp);
    // Only over the plotted span, not the y-label column beside it: a reading
    // taken there would name a segment the cursor is not actually on.
    let hover = ui
        .input(|i| i.pointer.hover_pos())
        .filter(|p| rect.contains(*p) && p.x >= px.left && p.x <= px.left + px.width);
    let hovered_seg = hover.and_then(|p| {
        spans
            .iter()
            .position(|(a, b)| p.x >= *a - 0.5 && p.x <= *b + 0.5)
    });
    let hover_x = hovered_seg.map(|i| {
        let (a, b) = spans[i];
        (a + b) * 0.5
    });

    let h = rect.height() / panels.len() as f32;
    for (i, panel) in panels.iter().enumerate() {
        let last = i + 1 == panels.len();
        let p_rect = Rect::from_min_size(
            Pos2::new(rect.left(), rect.top() + i as f32 * h),
            Vec2::new(rect.width(), h),
        );
        draw_panel(
            &painter, p_rect, panel, &px, &x_ticks, &spans, last, selected_x, hover_x,
        );
    }

    if let (Some(pos), Some(i)) = (hover, hovered_seg) {
        tooltip(&painter, rect, pos, d, i, s, layer_labels);
    }

    hovered_seg
        .filter(|_| response.clicked())
        .map(|i| d.segments[i].cp)
}

/// Screen x of a control point — the start of its segment, or the end of the
/// last one for the final control point.
fn cp_x(px: &PlotX, d: &BeamDynamics, cp: usize) -> f32 {
    if px.index_axis {
        return px.x(cp.min(d.segments.len()) as f32);
    }
    match d.segments.get(cp) {
        Some(g) => px.x(g.deg_from),
        None => px.x(d.segments[d.segments.len() - 1].deg_to),
    }
}

/// Tick positions in data space.
fn x_ticks(px: &PlotX) -> Vec<f32> {
    let span = px.hi - px.lo;
    let step = if px.index_axis {
        // Control points are whole numbers; a 0.5 step would label two ticks
        // with the same index.
        nice_step(span, 7.0).max(1.0).round()
    } else {
        angle_step(span)
    };
    let first = (px.lo / step).ceil() * step;
    let mut out = Vec::new();
    let mut v = first;
    while v <= px.hi + step * 0.01 && out.len() < 64 {
        out.push(v);
        v += step;
    }
    out
}

/// A gantry-angle tick step: the smallest conventional angle that keeps the
/// axis under ten ticks. A plain 1-2-5 step would label a 358° arc every 100°,
/// which is neither a round machine angle nor enough ticks to read by.
fn angle_step(span: f32) -> f32 {
    const STEPS: [f32; 12] = [
        1.0, 2.0, 5.0, 10.0, 15.0, 20.0, 30.0, 45.0, 60.0, 90.0, 120.0, 180.0,
    ];
    if !span.is_finite() || span <= 0.0 {
        return 1.0;
    }
    STEPS
        .iter()
        .copied()
        .find(|s| span / s <= 9.0)
        .unwrap_or(360.0)
}

/// A 1-2-5 step covering `span` in roughly `target` divisions.
fn nice_step(span: f32, target: f32) -> f32 {
    if !span.is_finite() || span <= 0.0 {
        return 1.0;
    }
    let raw = span / target.max(1.0);
    let mag = 10.0_f32.powf(raw.log10().floor());
    let n = raw / mag;
    let m = if n <= 1.0 {
        1.0
    } else if n <= 2.0 {
        2.0
    } else if n <= 5.0 {
        5.0
    } else {
        10.0
    };
    m * mag
}

/// Decimals for a value axis whose ticks are `step` apart.
fn decimals_for(step: f32) -> usize {
    if step >= 10.0 {
        0
    } else if step >= 1.0 {
        1
    } else if step >= 0.1 {
        2
    } else {
        3
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_panel(
    painter: &egui::Painter,
    rect: Rect,
    panel: &Panel,
    px: &PlotX,
    x_ticks: &[f32],
    spans: &[(f32, f32)],
    last: bool,
    selected_x: f32,
    hover_x: Option<f32>,
) {
    painter.rect_filled(rect, 0.0, BG);
    let plot = Rect::from_min_max(
        Pos2::new(px.left, rect.top() + 16.0),
        Pos2::new(
            px.left + px.width,
            rect.bottom() - if last { X_LABEL_H } else { 4.0 },
        ),
    );
    let title_pos = Pos2::new(rect.left() + 6.0, rect.top() + 2.0);
    let small = FontId::proportional(10.0);

    if plot.height() < 12.0 || plot.width() < 12.0 {
        return;
    }

    painter.text(
        title_pos,
        Align2::LEFT_TOP,
        &panel.title,
        FontId::proportional(11.0),
        TEXT_SECONDARY,
    );

    if let Some(reason) = &panel.unavailable {
        painter.text(
            plot.center(),
            Align2::CENTER_CENTER,
            reason,
            FontId::proportional(11.0),
            TEXT_SECONDARY,
        );
        frame(painter, rect);
        return;
    }

    // ── Axes ─────────────────────────────────────────────────────────────────
    let top = if panel.max > 0.0 {
        panel.max * 1.1
    } else {
        1.0
    };
    let y = |v: f32| plot.bottom() - (v / top).clamp(0.0, 1.0) * plot.height();
    let grid = Stroke::new(0.5, GRID);

    let y_step = nice_step(top, 3.0);
    let dec = decimals_for(y_step);
    let mut v = 0.0;
    while v <= top {
        let yy = y(v);
        painter.line_segment(
            [Pos2::new(plot.left(), yy), Pos2::new(plot.right(), yy)],
            grid,
        );
        painter.text(
            Pos2::new(plot.left() - 4.0, yy),
            Align2::RIGHT_CENTER,
            // A particle-count meterset (NP) runs to 1e11, far wider than the
            // axis margin.
            if top >= 1e5 {
                format!("{v:.1e}")
            } else {
                format!("{v:.dec$}")
            },
            small.clone(),
            TEXT_SECONDARY,
        );
        v += y_step;
    }
    for t in x_ticks {
        let xx = px.x(*t);
        if xx >= plot.left() - 0.5 && xx <= plot.right() + 0.5 {
            painter.line_segment(
                [Pos2::new(xx, plot.top()), Pos2::new(xx, plot.bottom())],
                grid,
            );
        }
    }
    let axis = Stroke::new(1.0, AXIS);
    painter.line_segment(
        [
            Pos2::new(plot.left(), plot.top()),
            Pos2::new(plot.left(), plot.bottom()),
        ],
        axis,
    );
    painter.line_segment(
        [
            Pos2::new(plot.left(), plot.bottom()),
            Pos2::new(plot.right(), plot.bottom()),
        ],
        axis,
    );

    // ── Series ───────────────────────────────────────────────────────────────
    for s in &panel.series {
        let stroke = if s.curve.is_empty() {
            Stroke::new(1.4, s.color)
        } else {
            Stroke::new(1.0, s.color.gamma_multiply(0.3))
        };
        let mut prev: Option<(f32, f32)> = None; // (screen x end, screen y)
        for (i, val) in s.vals.iter().enumerate() {
            let Some((x0, x1)) = spans.get(i).copied() else {
                continue;
            };
            let Some(v) = val else {
                prev = None;
                continue;
            };
            let yy = y(*v);
            if panel.filled {
                let bar = Rect::from_min_max(Pos2::new(x0, yy), Pos2::new(x1, plot.bottom()));
                painter.rect_filled(bar, 0.0, s.color.gamma_multiply(0.35));
            }
            painter.line_segment([Pos2::new(x0, yy), Pos2::new(x1, yy)], stroke);
            // Riser to the previous segment's level, so the steps read as one
            // curve rather than as a row of disconnected dashes.
            if let Some((px_end, py)) = prev
                && (px_end - x0).abs() < 1.5
            {
                painter.line_segment([Pos2::new(x0, py), Pos2::new(x0, yy)], stroke);
            }
            prev = Some((x1, yy));
        }
        for line in &s.curve {
            let pts: Vec<Pos2> = line
                .iter()
                .map(|&(x, v)| Pos2::new(px.x(x), y(v)))
                .collect();
            painter.add(egui::Shape::line(pts, Stroke::new(1.6, s.color)));
        }
    }

    // Nominal reference lines, dashed so they never read as data.
    for (limit, label) in panel.limits.iter().filter(|(l, _)| *l <= top) {
        let yy = y(*limit);
        painter.extend(egui::Shape::dashed_line(
            &[Pos2::new(plot.left(), yy), Pos2::new(plot.right(), yy)],
            Stroke::new(1.0, Color32::from_rgb(210, 120, 120)),
            5.0,
            4.0,
        ));
        painter.text(
            Pos2::new(plot.right() - 3.0, yy - 2.0),
            Align2::RIGHT_BOTTOM,
            label,
            small.clone(),
            Color32::from_rgb(210, 120, 120),
        );
    }

    // Legend, for a panel with more than one series.
    if panel.series.len() > 1 {
        let mut x = plot.right() - 4.0;
        for s in panel.series.iter().rev() {
            let g = painter.layout_no_wrap(s.label.clone(), small.clone(), s.color);
            let w = g.size().x;
            painter.galley(Pos2::new(x - w, plot.top() + 2.0), g, s.color);
            let sw =
                Rect::from_min_size(Pos2::new(x - w - 12.0, plot.top() + 5.0), Vec2::splat(7.0));
            painter.rect_filled(sw, 1.0, s.color);
            x -= w + 20.0;
        }
    }

    // ── Cursors ──────────────────────────────────────────────────────────────
    if selected_x >= plot.left() - 0.5 && selected_x <= plot.right() + 0.5 {
        painter.line_segment(
            [
                Pos2::new(selected_x, plot.top()),
                Pos2::new(selected_x, plot.bottom()),
            ],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 110)),
        );
    }
    if let Some(hx) = hover_x {
        painter.line_segment(
            [Pos2::new(hx, plot.top()), Pos2::new(hx, plot.bottom())],
            Stroke::new(0.5, Color32::from_rgba_unmultiplied(255, 255, 255, 80)),
        );
    }

    // ── X labels, on the bottom-most panel only ──────────────────────────────
    if last {
        for t in x_ticks {
            let xx = px.x(*t);
            if xx < plot.left() - 0.5 || xx > plot.right() + 0.5 {
                continue;
            }
            // The unwrapped angle positions the tick; the label shows the angle
            // the plan writes and the machine reads.
            let text = if px.index_axis {
                format!("{t:.0}")
            } else {
                format!("{:.0}", t.rem_euclid(360.0))
            };
            painter.text(
                Pos2::new(xx, plot.bottom() + 2.0),
                Align2::CENTER_TOP,
                text,
                small.clone(),
                TEXT_SECONDARY,
            );
        }
        painter.text(
            Pos2::new(plot.right(), rect.bottom() - 1.0),
            Align2::RIGHT_BOTTOM,
            if px.index_axis {
                "Control point"
            } else {
                "Gantry angle (°)"
            },
            small,
            TEXT_SECONDARY,
        );
    }

    frame(painter, rect);
}

fn frame(painter: &egui::Painter, rect: Rect) {
    painter.rect_stroke(rect, 0.0, Stroke::new(0.5, FRAME), egui::StrokeKind::Inside);
}

/// The readout for the hovered segment — one box for every panel, since all of
/// them describe the same segment.
#[allow(clippy::too_many_arguments)]
fn tooltip(
    painter: &egui::Painter,
    rect: Rect,
    pos: Pos2,
    d: &BeamDynamics,
    i: usize,
    s: &DynamicsSettings,
    layer_labels: &[String],
) {
    let g = &d.segments[i];
    let (dec, unit) = meterset_unit(d);
    let mut lines = vec![format!(
        "CP {} → {}   {:.1} → {:.1}°   {:+.1}°",
        g.cp + 1,
        g.cp + 2,
        g.deg_from.rem_euclid(360.0),
        g.deg_to.rem_euclid(360.0),
        g.sweep_deg,
    )];
    let mut second = format!("+{} {unit}", d.unit.format(g.meterset, dec));
    if let Some(m) = g.mu_per_deg {
        second.push_str(&format!("   {} {unit}/°", d.unit.format(m, dec)));
    }
    lines.push(second);

    // The per-second line exists only under the dose-rate assumption, and says
    // so on its face rather than leaving a bare number to be taken for fact.
    let seconds = (s.gantry_unit == GantryUnit::PerSecond)
        .then(|| d.seconds_at(i, s.dose_rate))
        .flatten();
    if let Some(sec) = seconds {
        let mut l = format!("{sec:.2} s at {:.0} MU/min", s.dose_rate);
        if let Some(dps) = d.gantry_deg_per_s(i, s.dose_rate) {
            l.push_str(&format!("   {dps:.1} °/s mean"));
        }
        lines.push(l);
    } else if s.gantry_unit == GantryUnit::PerSecond
        && d.unit == MetersetUnit::MU
        && g.meterset <= 0.0
        && g.sweep_deg.abs() > 1e-3
    {
        lines.push("beam off: the gantry turns with no MU, so no time or °/s".to_owned());
    }

    let per = if d.rotates { "mm/°" } else { "mm/seg" };
    for (l, f) in g.fastest.iter().enumerate() {
        let name = if d.layers > 1 {
            layer_labels
                .get(l)
                .cloned()
                .unwrap_or_else(|| format!("L{}", l + 1))
        } else {
            "MLC".to_owned()
        };
        match f {
            Some(f) => {
                let mut l = format!(
                    "{name}  leaf {} {}  {:.2} {per} ({:.1} mm",
                    f.number,
                    if f.bank_b { "B" } else { "A" },
                    f.speed,
                    f.delta_mm,
                );
                if let Some(sec) = seconds
                    && sec > 0.0
                {
                    l.push_str(&format!(", {:.0} mm/s", f.delta_mm / sec));
                }
                l.push(')');
                lines.push(l);
            }
            None if g.leaves_still.get(l) == Some(&true) => {
                lines.push(format!("{name}  leaves still"))
            }
            None => lines.push(format!("{name}  —")),
        }
    }

    let galley =
        painter.layout_no_wrap(lines.join("\n"), FontId::proportional(11.0), Color32::WHITE);
    let tl = Pos2::new(
        (pos.x + 14.0).min(rect.max.x - galley.size().x - 10.0),
        (pos.y - galley.size().y - 8.0).max(rect.min.y + 4.0),
    );
    let bg = Rect::from_min_size(tl, galley.size() + Vec2::splat(6.0));
    painter.rect_filled(bg, 3.0, Color32::from_rgba_unmultiplied(20, 20, 20, 230));
    painter.rect_stroke(
        bg,
        3.0,
        Stroke::new(0.5, Color32::from_gray(90)),
        egui::StrokeKind::Outside,
    );
    painter.galley(bg.min + Vec2::splat(3.0), galley, Color32::WHITE);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis(lo: f32, hi: f32, flip: bool) -> PlotX {
        PlotX {
            left: 100.0,
            width: 200.0,
            lo,
            hi,
            flip,
            index_axis: false,
        }
    }

    #[test]
    fn a_descending_arc_still_runs_left_to_right() {
        // 181 → 179 CW unwraps to 181 → 539, and a CC arc to 181 → -177. Plan
        // order must read left to right either way, so the descending one flips.
        let cw = axis(181.0, 539.0, false);
        assert!(cw.x(181.0) < cw.x(539.0));
        let cc = axis(-177.0, 181.0, true);
        assert!(
            cc.x(181.0) < cc.x(-177.0),
            "the beam's first angle is leftmost"
        );
    }

    #[test]
    fn the_axis_spans_exactly_the_plot_width() {
        let a = axis(0.0, 100.0, false);
        assert!((a.x(0.0) - 100.0).abs() < 1e-3);
        assert!((a.x(100.0) - 300.0).abs() < 1e-3);
        assert!((a.x(50.0) - 200.0).abs() < 1e-3);
    }

    #[test]
    fn a_full_arc_is_ticked_at_a_round_machine_angle() {
        // 358° at 45° gives eight ticks; 100°, which a 1-2-5 step would pick, is
        // neither round nor readable.
        assert_eq!(angle_step(358.0), 45.0);
        assert_eq!(angle_step(90.0), 10.0);
        assert_eq!(angle_step(4.0), 1.0);
        assert_eq!(angle_step(0.0), 1.0);
        assert_eq!(angle_step(f32::NAN), 1.0);
    }

    #[test]
    fn control_point_ticks_are_whole_numbers() {
        let px = PlotX {
            left: 0.0,
            width: 100.0,
            lo: 0.0,
            hi: 2.0,
            flip: false,
            index_axis: true,
        };
        for t in x_ticks(&px) {
            assert_eq!(t, t.round(), "tick {t} is not a control-point index");
        }
    }

    #[test]
    fn value_axis_steps_are_round_and_labelled_to_a_useful_precision() {
        assert_eq!(nice_step(3.3, 3.0), 2.0);
        assert_eq!(nice_step(0.0, 3.0), 1.0);
        assert_eq!(decimals_for(nice_step(3.3, 3.0)), 1);
        assert_eq!(decimals_for(nice_step(0.3, 3.0)), 2);
        assert_eq!(decimals_for(nice_step(300.0, 3.0)), 0);
    }
}
