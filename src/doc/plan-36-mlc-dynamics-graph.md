# plan-36 — MLC dynamics graph (per-segment meterset, MU/°, leaf and gantry speed)

A button in the standalone MLC viewer opens a graph of what the beam *does*
between its control points, plotted against the gantry angle the control points
carry:

- **meterset per segment** — the delta of CumulativeMetersetWeight from one
  control point to the next, not the cumulative value;
- **MU per degree** — the same delta divided by the segment's gantry rotation;
- **maximum leaf speed, per MLC layer** — every leaf position compared with its
  position at the previous control point, in mm per degree of gantry rotation,
  reporting the fastest leaf;
- **gantry speed** — the segment's rotation, in degrees per segment and, under
  an assumed dose rate, in degrees per second.

Scope note, as in plan-19: this lives in the **standalone MLC viewer**
(`src/ui/mlc_view.rs`). The MPR viewer's `info_pane/mlc_pane.rs` is not a target
— it is a sidebar pane showing the aperture against anatomy and has no room for
a plot. Nothing shared with it is touched, so it could grow a compact version
later without rework.

## 1. What the numbers are

Every one of these is a **segment** quantity: `n` control points give `n − 1`
segments, and a value belongs to the interval between control point `i` and
`i + 1`, not to a control point. They are therefore drawn as *steps* spanning
each segment's angle range, never as a point-to-point line through the control
points — a line would imply the value varies continuously inside a segment,
which is exactly what it does not do.

They also split cleanly in two, and the UI must not blur the distinction:

- **What the plan fixes** — meterset per segment, MU/°, leaf travel in mm and
  mm/°, and the rotation per segment. These are read straight out of the object.
- **What only a machine model gives** — anything per *second*. A plan carries no
  time. Gantry speed in °/s, leaf speed in mm/s and the beam's duration all
  follow from an **assumed dose rate**, and are derived quantities with an
  assumption attached (§1.4).

### 1.1 The x axis

Use the **unwrapped** gantry angle, `RtPlanBeam::gantry_trajectory().deg`, not
the raw `RtControlPoint::gantry_angle_deg`. The raw angle is confined to 0–360,
so a CW arc from 181° to 179° folds back over itself and every segment past 360°
lands on top of an earlier one. `deg` accumulates the signed per-segment
rotation, resolving direction from GantryRotationDirection with the fallbacks
`gantry_trajectory` already implements, and may legitimately leave the range
(181 → 539).

**Tick labels show the wrapped angle** (`BeamTrajectory::wrapped_at`), because
that is the number the plan writes and the number on the machine; the *position*
of the tick comes from the unwrapped value. A 358° arc then reads
`181 · 231 · 281 · 331 · 21 · 71 · 121 · 179`, in order, left to right.

Two degenerate cases, both real:

- **A static beam** (`!trajectory.is_arc()` — under 1° of total travel). There is
  no angle axis and mm/° is undefined. The x axis switches to the
  **control-point index**, the speed panel to **mm per segment**, and a caption
  says so. Refusing to draw anything would be worse: step-and-shoot IMRT is
  exactly where per-segment leaf travel is worth seeing.
- **A stationary segment inside an arc** (|Δangle| below `MOVE_EPS`, common at
  the ends of an arc and wherever a plan parks the gantry). The speed is
  undefined there, so the curve breaks rather than dividing by ~0; the count of
  such segments goes in a footnote.

A beam whose gantry swings back (`trajectory.runs.len() > 1`) retraces part of
the axis, so its curves overlap. That is rare and non-conforming enough that a
footnote naming it is the right answer, rather than switching the whole axis to
cumulative travel.

### 1.2 Meterset per segment, and MU per degree

Do **not** re-derive this from `cumulative_meterset_weight`.
`RtPlanBeam::segment_meterset()` already resolves the fallback ladder —
CumulativeMetersetWeight normalised by FinalCumulativeMetersetWeight →
CumulativeDoseReferenceCoefficient → an equal share — clamps a decreasing series
to zero, and scales to MU when BeamMeterset is present. `rt_plan.rs` states
outright that it lives there so no caller re-implements it, and the viewer
already caches it per beam (`MlcView::meterset`), which also keeps its `warn!`
from firing every frame.

So the y unit is MU, or *fraction of beam* when the plan carries no BeamMeterset,
and `SegmentMeterset::{unit, source}` drive the axis label and the warnings —
the same set `mlc_fluence::notes` shows. `MetersetSource::Uniform` deserves the
loudest one: the curve is then a perfectly flat artefact of the fallback, and a
flat delivery profile is a plausible-looking thing to read off a graph.

**MU/°** is that same value divided by the segment's rotation:

```
mu_per_deg = meterset / |deg[i+1] − deg[i]|
```

It is worth its own panel rather than being left for the reader to divide,
because it is *the* quantity a VMAT plan actually fixes. On the machine, dose
rate and gantry speed are both free; what the plan pins down is their ratio.
Everything the delivery has to trade off follows from this curve: where MU/°
peaks, the machine must either raise the dose rate or slow the gantry, and one
of the two will hit its limit first. A flat MU/° arc is a constant-dose-rate
delivery; a spiky one is not deliverable at constant anything.

Same units as the meterset panel divided by degrees — `MU/°`, or `× beam/°`
when the plan carries no BeamMeterset — and the same undefined-where-stationary
rule as the leaf speed (§1.3): the curve breaks across a segment that does not
rotate, and the whole panel is unavailable for a static beam, where the honest
answer is that the beam delivers all its MU at one angle.

### 1.3 Maximum leaf speed, per layer

For segment `i`, layer `l`, position index `k`:

```
speed = |pos[i+1][l][k] − pos[i][l][k]| / |deg[i+1] − deg[i]|      mm/°
```

and the reported value is the maximum over `k`, together with *which* leaf
attained it — that identity is what makes the graph actionable.

- **One series per layer**, parallel to `mlc.layers`, whose index is identity
  (CLAUDE.md). Drawn in `mlc_view::layer_color(l)` so the graph, the aperture
  canvas legend and the leaf table all name a layer the same way. A stacked MLC
  gets two curves; they are not summed or intersected — this is a mechanical
  quantity per bank, not an aperture.
- **All leaf positions are compared**, parked ones included; the fastest leaf is
  by definition not parked, and filtering first would only cost time.
- Leaf identity follows the leaf table's convention (`draw_leaf_table`):
  `half = positions.len() / 2`, bank A for `k < half`, bank B otherwise, leaf
  number `k % half + 1`.
- A segment is **incomparable** for a layer when either control point carries no
  positions for it or the two vectors differ in length — the same rule
  `moving_leaves_of_layer` applies. That layer's curve breaks there; the count
  goes in a footnote.

**What this is not**, stated in the UI and not only here: mm/° is the
gantry-normalised leaf travel the plan demands, and it is assumption-free. The
machine's actual limit is in mm/s, which the plan does not fix — §1.4 derives it
under an assumed dose rate, and only there does comparing against a leaf-speed
limit mean anything.

### 1.4 Gantry speed, and the time model

Two forms, and the difference matters:

- **°/segment** — `|sweep_deg|`, the rotation the plan puts between two control
  points. Assumption-free, and really a statement about how finely the arc is
  sampled: a plan with 2° spacing and one with 4° spacing modulate differently
  even at the same MU.
- **°/s** — needs a duration, and a plan carries no time. It follows from an
  **assumed dose rate**:

```
seconds      = meterset_MU / (dose_rate_MU_per_min / 60)
gantry_deg_s = |sweep_deg| / seconds
leaf_mm_s    = delta_mm    / seconds        (the same division, per leaf)
```

Read this as a **bound, not a prediction**: at the assumed dose rate the segment
takes the shortest time it can, so the derived gantry and leaf speeds are the
*fastest the segment would have to move*. Where that exceeds the machine's
limit, the delivery cannot run at full dose rate there — the machine throttles
back, which is precisely the thing this panel exists to reveal. Summed over the
beam it gives a lower bound on beam-on time, worth putting in the window's
summary line (`≥ 42 s at 600 MU/min`).

Decisions:

- **Dose rate is a setting**, a number field in the window defaulting to
  **600 MU/min** — the conventional flattened-beam maximum. FFF beams run far
  higher (1400–2400), which is exactly why it must be editable rather than
  baked in. It sits beside the panel toggles, in the spirit of the fluence
  window's leaf-transmission option, and is labelled as an assumption.
- **A nominal 6 °/s reference line**, dashed, on the gantry panel — one rotation
  per minute, what a C-arm linac does. Without a reference a °/s figure means
  nothing to the reader; labelled *nominal*, since it is not a commissioned
  value for any particular machine. The same option can put a nominal leaf-speed
  line on the speed panel, but the useful figure there spans 25–65 mm/s across
  MLC models, so it is off by default.
- **No MU, no seconds.** When `MetersetUnit::FractionOfBeam` (no BeamMeterset in
  the plan) there is nothing to convert: the °/s mode is disabled with a note
  saying why, and the gantry panel falls back to °/segment. Same for a static
  beam, where every one of these is zero.

The time model is a pure function of `(meterset, sweep_deg, dose_rate)`, so it
lives as small methods on the segment rather than in the cached computation —
changing the dose rate then costs nothing and invalidates nothing.

## 2. Model — `src/model/mlc_dynamics.rs`

New file, mirroring the `model/fluence.rs` ↔ `ui/mlc_fluence.rs` split: the
derivation is UI-independent and testable, the drawing is not.

```rust
/// The fastest-moving leaf of one layer across one segment.
pub struct LeafSpeed {
    pub layer: usize,
    /// Index into that layer's position vector (bank A then bank B).
    pub index: usize,
    /// 1-based leaf number within its bank, as the leaf table numbers it.
    pub number: usize,
    pub bank_b: bool,
    pub delta_mm: f32,
    /// mm per degree, or mm across the segment when the beam does not rotate.
    pub speed: f32,
}

/// One segment, control point `cp` → `cp + 1`.
pub struct SegmentDynamics {
    pub cp: usize,
    /// Unwrapped gantry angle at each end, and the signed rotation between them.
    pub deg_from: f32,
    pub deg_to: f32,
    pub sweep_deg: f32,
    /// `SegmentMeterset::per_segment[cp]`, in that struct's unit.
    pub meterset: f32,
    /// `meterset / |sweep_deg|`. `None` where the gantry did not move.
    pub mu_per_deg: Option<f32>,
    /// Per layer, parallel to `mlc.layers`. `None` where the segment carries no
    /// comparable positions for the layer, or the gantry did not move.
    pub fastest: Vec<Option<LeafSpeed>>,
}

pub struct BeamDynamics {
    pub segments: Vec<SegmentDynamics>,
    pub layers: usize,
    pub unit: MetersetUnit,
    pub source: MetersetSource,
    /// False when the gantry never turns: speeds are mm per segment and the
    /// x axis is the control-point index.
    pub rotates: bool,
    /// Axis scaling and the summary line.
    pub max_meterset: f32,
    pub max_mu_per_deg: f32,
    pub max_sweep_deg: f32,
    pub max_speed_per_layer: Vec<f32>,
    /// Σ meterset — with a dose rate it gives the beam's minimum on-time.
    pub total_meterset: f32,
    /// Footnote counts.
    pub stationary_segments: usize,
    pub incomparable_segments: usize,
}

/// The time model of §1.4 — a pure function of the segment and the assumed dose
/// rate, so nothing here is cached and changing the rate invalidates nothing.
impl BeamDynamics {
    /// Duration of segment `i` at `mu_per_min`, in seconds — a lower bound,
    /// since the machine throttles the dose rate wherever an axis limit binds.
    /// `None` unless `unit` is MU and both the meterset and the rate are
    /// positive, which is why these hang off the beam rather than the segment.
    pub fn seconds_at(&self, i: usize, mu_per_min: f32) -> Option<f32>;

    /// Gantry speed across segment `i` at `mu_per_min`, °/s — correspondingly
    /// an upper bound. Leaf mm/s is `LeafSpeed::delta_mm / seconds_at(i, …)`.
    pub fn gantry_deg_per_s(&self, i: usize, mu_per_min: f32) -> Option<f32>;

    /// Σ of `seconds_at` — the beam's minimum on-time. `None` on the same terms.
    pub fn min_beam_seconds(&self, mu_per_min: f32) -> Option<f32>;
}

/// `None` for a beam with fewer than two control points.
pub fn beam_dynamics(beam: &RtPlanBeam, ms: &SegmentMeterset) -> Option<BeamDynamics>;
```

`beam_dynamics` takes the already-resolved `SegmentMeterset` rather than calling
`segment_meterset()` itself, so the ladder and its warning stay a once-per-beam
event owned by the viewer's cache. It calls `gantry_trajectory()` once.

Re-export `BeamDynamics`, `SegmentDynamics`, `LeafSpeed` and `beam_dynamics`
from `model/mod.rs` alongside the other RT items.

### 2.1 Tests (machine-independent, no fixtures)

In the new file's `mod tests`:

- a two-control-point arc with a known Δangle and a known leaf step gives the
  exact mm/°;
- the fastest leaf is picked across both banks, and a bank-B winner reports
  `bank_b` and its leaf number correctly;
- a static beam reports `rotates == false` and mm-per-segment values;
- a stationary segment inside a rotating beam yields `None` and increments
  `stationary_segments`;
- disagreeing leaf-vector lengths yield `None` and increment
  `incomparable_segments`;
- a dual-layer beam produces one entry per layer, each with its own winner;
- `meterset` equals `SegmentMeterset::per_segment` element for element;
- `mu_per_deg` is the meterset over the sweep, and `None` on a stationary
  segment — the one case where dividing would blow up;
- `seconds_at` converts as documented (10 MU at 600 MU/min is 1 s), returns
  `None` for `MetersetUnit::FractionOfBeam`, and `gantry_deg_per_s` divides the
  sweep by it (4° in 1 s is 4 °/s).

These need the beam builders `rt_plan.rs` already has in its test module
(`beam`, `dense_arc`, `with_weights`, `with_leaves`, `one_layer`, `stacked`).
Promote that module and those functions to `pub(crate)` — a three-line,
`cfg(test)`-only change — rather than copying a 30-line `RtPlanBeam` literal
into a second file, where it would drift the next time the struct grows a field.

## 3. UI — `src/ui/mlc_dynamics.rs`

Follows `mlc_fluence`'s shape: a small settings struct the viewer owns, a cache
keyed by beam index, and a context-level window.

```rust
/// Which panels are drawn, and the one modelling assumption. Cheap to copy and
/// compare, like `FluenceSettings`.
pub struct DynamicsSettings {
    pub open: bool,
    /// Panel toggles, in draw order. All on by default.
    pub show_meterset: bool,
    pub show_mu_per_deg: bool,
    pub show_leaf_speed: bool,
    pub show_gantry: bool,
    /// Gantry panel unit. `PerSecond` needs `dose_rate`; it falls back to
    /// `PerSegment` for a plan without BeamMeterset.
    pub gantry_unit: GantryUnit,      // PerSegment | PerSecond
    /// Assumed maximum dose rate, MU/min. 600 by default.
    pub dose_rate: f32,
    /// Dashed nominal 6 °/s line on the gantry panel. On by default; the
    /// leaf-speed equivalent is not, since the figure varies 25–65 mm/s by MLC.
    pub gantry_limit_line: bool,
}

pub struct DynamicsCache { beam: usize, data: BeamDynamics }

pub fn ensure(cache: &mut Option<DynamicsCache>, beam_idx: usize,
              beam: &RtPlanBeam, ms: &SegmentMeterset);

/// Returns a control point to select, when a segment was clicked.
pub fn window(ctx: &egui::Context, s: &mut DynamicsSettings,
              cache: Option<&DynamicsCache>, selected_cp: usize) -> Option<usize>;
```

Returning the clicked control point instead of mutating keeps to the repo's
deferred-changes rule: the caller applies it after the closure returns.

### 3.1 Plot

Hand-drawn with `egui::Painter`, like `info_pane/dvh_pane::draw_dvh_plot` —
there is no plotting dependency in the crate and this needs no more than that
one does. Up to four stacked panels inside the window's available rect, sharing
one x axis, with the DVH plot's margin/grid/tick/axis-title treatment. Each is a
step across its segment's angle span; only the bottom-most enabled panel draws
the x tick labels, so three axis label strips are not spent on one shared axis:

1. **Meterset per segment** — filled to the baseline, in a neutral amber. Axis
   label `MU` or `× beam`.
2. **MU/°** — the same colour one step lighter, so the pair reads as one family
   and neither is confused with a speed. Axis label `MU/°`. Breaks at
   stationary segments.
3. **Max leaf speed** — one step polyline per layer in `layer_color(l)`, so the
   graph, the canvas legend and the leaf table agree on what `X1` means.
   Breaks at undefined segments. Axis `mm/°`, or `mm/seg` for a static beam.
   mm/s appears in the hover readout but **not** as a second axis label: the
   segment durations differ, so mm/s is not a fixed multiple of mm/° and one
   axis cannot carry both scales.
4. **Gantry speed** — one step polyline in a cool grey. Axis `°/seg` or `°/s`,
   the latter with its dashed nominal 6 °/s line.

Above the panels, one compact option row: the four panel checkboxes, the gantry
unit selector, and the dose-rate field (disabled, with a tooltip saying why,
when the plan carries no BeamMeterset). Below the panels, a summary line —
`204.7 MU · 358° · peak 1.9 MU/° · fastest leaf 4.2 mm/° · ≥ 20 s at 600 MU/min`.

Shared across all panels:

- a vertical marker at the selected control point, so scrolling the canvas
  visibly moves the cursor here;
- hover: one vertical guide through every panel plus a single tooltip box (the
  canvas tooltip's style) — `CP 41 → 42 · 214.0 → 218.0° · 4.0° · +3.2 MU ·
  0.80 MU/°`, then the derived line `0.32 s · 12.5 °/s` when a dose rate is in
  force, then one line per layer: `X1  leaf 23 B  4.2 mm/° (16.8 mm, 52 mm/s)`;
- click anywhere in the plot selects that segment's first control point — the
  same gesture the canvas already gives to the scroll wheel.

A panel whose quantity is unavailable (MU/° on a static beam, °/s without
BeamMeterset, leaf speed on a beam with no MLC) draws its frame with a centred
italic caption saying why, rather than vanishing — a panel that disappears
looks like a bug, and the reason is the interesting part.

Under everything, the footnote block: the `MetersetSource`/`MetersetUnit`
warnings in `mlc_fluence::notes`' wording and colour, the stationary and
incomparable segment counts, the swing-back note, and the two standing caveats —
that mm/° is not a machine speed limit, and that every per-second figure is a
bound derived from an assumed dose rate, not a delivery time the plan states.
Wrap or clip these — never let a footnote decide the window width, or a
resizable window ratchets itself wider every frame (the reason `mlc_fluence`'s
options live in a fixed-width window).

The window is `egui::Window::new("Beam dynamics").id(egui::Id::new("mlc_dynamics"))`,
resizable, `default_size([660.0, 620.0])` — four panels want the height, and the
checkboxes let a reader cut back to the two they care about — drawn from
`MlcView::show` where the fluence options window already is; only the active tab
draws, so two open MLC tabs never contend for it.

## 4. Wiring — `src/ui/mlc_view.rs`

- Two fields on `MlcView`: `dynamics: mlc_dynamics::DynamicsSettings` and
  `dynamics_cache: Option<mlc_dynamics::DynamicsCache>`; clear the cache in
  `set_plan` (a new plan reuses beam index 0).
- A `Dynamics…` button on header row 2, after the Fluence readout, behind a
  `detail_sep`. Disabled with an explanatory tooltip when the beam has fewer
  than two control points, since there is then no segment to plot.
- In `show()`, after `draw_mlc_view` (which is what fills `self.meterset`):
  `ensure` from the cached `(beam_idx, SegmentMeterset)` — skipping when that
  cache is absent, as it is when `draw_center` bailed out early — then call
  `window` and apply any returned control point to `self.selected_cp`.

Nothing about the existing panes, the canvas or the fluence layer changes.

## 5. Documentation

`doc/viewers.md`, MLC Viewer section: a `### Beam dynamics` subsection after the
fluence one — what the four panels show, that every value is per segment, the
static-beam fallback, the mm/° caveat, and, in its own short paragraph, that the
dose rate is an assumption the reader sets and that everything per second
follows from it as a bound.

## 6. Verification

`cargo build`, `cargo clippy --all-targets`, `cargo test`, then a manual GUI
checklist (the `find-test-data` skill locates the plans):

1. **VMAT arc** — all four panels populated; the x axis reads as machine angles
   in plan order across the 0/360 crossing; clicking a segment moves the control
   point selection; scrolling the canvas moves the marker in every panel.
2. **Static IMRT beam** — axis switches to the control-point index, leaf speed to
   mm per segment, MU/° and gantry panels carry their captions saying why.
3. **Dual-layer plan** — two speed curves, colours matching the canvas legend,
   each reporting its own fastest leaf in the tooltip.
4. **Plan with no meterset weights** — warning footnote, flat meterset and MU/°
   curves.
5. **Plan with no BeamMeterset** — the dose-rate field is disabled with its
   tooltip, the gantry panel stays in °/segment, no per-second figure anywhere.
6. **Dose rate edited** — 600 → 1200 MU/min halves the °/s and mm/s figures and
   the minimum beam time, and changes nothing in the mm/° or MU/° panels.
7. **Beam with no MLC** — the other three panels still draw, the speed panel
   says the beam has no MLC.
8. **Single-control-point beam** — the button is disabled with its tooltip.
9. Panel checkboxes — turning panels off redistributes the height and leaves the
   x tick labels on the bottom-most one; all four off leaves a caption, not a
   crash.
10. Two MLC tabs open at once — the window follows the active tab.

## 7. Deliberately not in this change

- Highlighting the fastest leaf's row in the leaf table when a segment is
  selected. Attractive, but it couples two views that are currently independent.
- Checking the derived speeds against real machine limits and flagging
  undeliverable segments. That needs a machine model — per-MLC leaf limits,
  gantry limits, the dose-rate range — which nothing in this codebase carries
  and which no plan object supplies. The nominal reference lines are as far as
  an unconfigured viewer should go.
- A compact version of the graph in the MPR viewer's MLC pane.
