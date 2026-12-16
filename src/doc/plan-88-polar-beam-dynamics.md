# plan-88 — Polar beam-dynamics view and aperture metrics

Follow-up to plan-36. The Beam dynamics window of the standalone MLC viewer
(`src/ui/mlc_dynamics.rs`) draws its panels stacked on one shared linear gantry
axis. This plan adds:

- **A. A polar view** of the same panels: one round chart per quantity, the angle
  around the circle being the gantry angle, the distance from the centre the value.
  A grid of small charts, switchable against the existing linear view.
- **B. New per-beam quantities**: collimator speed, control-point density, average
  leaf gap and aperture complexity (Younge). All of them can be read from the plan;
  no new DICOM parsing is needed.
- **C. (separate, later) A delivery-time model** that turns the per-second numbers
  from a dose-rate-only bound into an estimate limited by each axis, and adds a
  dose-rate panel.

A and B go in one change; C is its own step because it changes what the existing
°/s figures mean, not just how they are drawn.

Scope as in plan-36: the standalone MLC viewer only. The MPR viewer's
`info_pane/mlc_pane.rs` is not touched.

## 0. Reference implementation

The reference screenshot comes from **PlanDeliverySimulator**
(`C:\dev\github\PlanDeliverySimulator`, a single file, `RP_Delivery_Simulator.html`,
plus a README that documents its formulas). The definitions below are taken from
there. Where this plan deliberately differs, the section says so, so that numbers
compared side by side can be explained:

| Quantity | Simulator function | Here |
|---|---|---|
| Avg leaf gap | `calculateAverageLeafGap` | §2.4: same formula; **we clip to the jaws, it does not** |
| Plan complexity (Younge) | `calculateApertureEdgePerimeters`, `EDGE_COMPLEXITY_C1/C2` | §2.4: same (leaf-side perimeter / area); jaw clipping as above |
| CP density | `calculateCpDensity`, `DENSITY_WINDOW_DEGREES = 1` | §2.3: same |
| MIsport | `calculateModulationIndex`, `K_MISPORT_COLL`, `MI_GANTRY_DIFF_EPSILON` | §2.5: same |
| Collimator speed | `deltaCollAngle` in `calculateSegmentTimes` | §2.2: same (absolute, wrapped ≤ 180°) |
| Max MLC speed | over the *effective* (intersected) positions | stays **per layer** (plan-36 §1.3): a mechanical quantity per bank |
| Dose rate, °/s speeds | `calculateSegmentTimes` + `calculateContinuousMoveTimesForDistances` | Part C (§4) |
| Local MIt, MCSv | `localMItFactor`, `calculateMCSForScope` | not in this change (§9) |

The simulator's beam-level summaries weight each control point's value by the
meterset of the segment that **starts** there (`computeBeamApertureSummaryMetricsFromControlPoints`;
the last control point gets weight 0). We use the same weighting, so beam
summaries can be compared.

## 1. Polar view

### 1.1 Geometry

The gantry angle goes around the circle as the machine defines it (IEC 61217):
**0° at the top, increasing clockwise**, 90° on the right. For a gantry angle `g`
and screen radius `r` around centre `c`:

```
x = c.x + r · sin(g)
y = c.y − r · cos(g)
```

The unwrapped angle (`SegmentDynamics::deg_from/deg_to`) goes straight in, since
sine and cosine wrap by themselves; no `rem_euclid` is needed.

**Radius** is linear in the value, with an **inner hole**:

```
r = r0 + (v / top) · (R − r0),     r0 = 0.1 · R,   top = panel.max · 1.1
```

Without the hole, small values collapse into the centre point and cannot be told
apart from zero. The hole's rim is the zero line, drawn as a thin circle. (The
simulator uses the same 10 % hole, `plotMinRadius`.)

The simulator scales its speed panels to the **machine limit** rather than the data
maximum, so the outer edge means "at the limit". We have no machine limits until
Part C, so `top` follows the data. When C adds limits, the speed panels gain the
option to scale to them.

**No filled areas in polar.** A filled sector's area grows with r², so a filled
meterset would make peaks look several times larger than they are. In polar every
series is a line, including the meterset (filled in linear). That is a deliberate
difference between the two views, not an oversight.

### 1.2 Drawing a panel

Each panel is a square cell:

- background, concentric grid rings at the `nice_step` values the linear y axis
  uses (same `decimals_for` labelling), with the value labels placed along the 0°
  spoke;
- spokes every 45°, labelled 0 · 45 · … · 315 outside the outer ring;
- the **outer value** (`top`) in the cell's top-right corner, as in the reference;
- **the arc's covered span** as a faint wedge behind the data. A 200° arc leaves
  160° empty, and without the wedge an empty angle reads as "value zero". Radial
  lines at the arc's start and end angles (the simulator's orange lines);
- **stationary clusters**: runs of consecutive control points with the same gantry
  angle (|Δ| < 1e-4°, the simulator's `computeStampClusters`), as a short heavy
  tick across the outer ring at that angle. A stationary segment has no angular
  width, so its value cannot appear on the circle at all. The tick at least says
  something is there, and hovering it (within a few pixels of the tick) shows the
  cluster's segments in the tooltip. The simulator also draws small value strips
  outside the ring for each cluster (the faint boxes in the screenshot); see §9;
- each segment as an **arc at radius r(v) from `deg_from` to `deg_to`**, sampled
  at ≤ 2° steps, plus a **radial riser** to the previous segment's radius where
  the two meet. This is the polar version of the linear view's steps, with the same
  rule: a segment value is never drawn as a line through the control points;
- curves (`Series::curve`, the gantry acceleration profile and the per-control-point
  quantities of §2) as polylines through `(angle, r(v))`, also resampled at ≤ 2° so
  long chords don't cut across the circle;
- limit lines (6 / 15 °/s) as **dashed circles**, labelled at their 0° crossing;
- the title above the cell, the legend for multi-series panels (dual-layer leaf
  speed) under it.

The selected control point is a **radial line from the hole to the outer ring
with a dot on the ring**. The hovered segment is a fainter radial guide. Both are
drawn in every cell, as the vertical cursors are drawn through every linear panel.

### 1.3 Layout

`fn grid_layout(n: usize, rect: Rect, title_h: f32) -> Vec<Rect>`: try every column
count 1..=n, take the one giving the largest square cell, and centre the grid. It
is a pure function, tested (§5). Below a minimum cell side (~140 px) the view
draws a "window too small" caption rather than unreadable charts.

### 1.4 Hover and click

The cursor's cell gives the angle (`atan2`, converted into the IEC sense) and
radius. Segment lookup:

1. candidates: every segment whose angular span, taken mod 360, contains the
   cursor angle;
2. if there is more than one (a gantry that reverses or travels more than 360°),
   take the one whose drawn radius **in this cell** is nearest the cursor's
   radius; ties go to the earlier segment;
3. nothing outside the arc's covered span.

A beam that reverses already carries its "retraces" note (`reverses`). In polar
the overlap is just as real, and rule 2 is what makes it usable.

The tooltip is the existing `tooltip()`, unchanged: it describes a segment, not
a view. A click selects `segments[i].cp`, returned from `window()` exactly as
now (deferred-change rule).

### 1.5 Settings and fallbacks

```rust
pub enum DynamicsView { Linear, Polar }
// DynamicsSettings gains
pub view: DynamicsView,   // Linear by default
```

A `Linear | Polar` selector at the start of the option row. **A beam that does not
rotate** (`!d.rotates`) has no angle to plot against: Polar is disabled with a
tooltip saying why, and the view draws linear regardless of the setting (the
setting itself is not overwritten, so the next arc beam opens in polar again).

A panel whose quantity is unavailable draws its cell with the centred caption, as
it does in linear.

## 2. New quantities

All are computed once per beam in `model::beam_dynamics` and cached with it. None
depends on the dose rate.

### 2.1 Segment vs control-point quantities

The plan-36 quantities are **segment** quantities, drawn as steps. Aperture
metrics (§2.3, §2.4) are **control-point** quantities: the aperture exists *at* a
control point, and the leaves move linearly between control points. They are
therefore drawn as a **line through the control points** (`Series::curve` with
empty `vals`). That is the one case where a line through the control points is
the right drawing. The tooltip for a hovered segment shows the values at both of
its control points.

### 2.2 Collimator speed (segment)

`SegmentDynamics::collimator_sweep_deg`: the **shortest signed** difference of
`collimator_angle_deg` between the two control points (wrapped into
(−180, 180], since a collimator does not do full turns). The panel plots its
absolute value, as the simulator does. The panel offers
`°/seg`, and `°/s` under the dose-rate assumption via a `BeamDynamics` method
parallel to `gantry_deg_per_s`.

Most VMAT plans hold the collimator still. Rather than drawing a flat zero, the
panel then shows the caption "The collimator does not move during this beam
(N°)." That says more than an empty chart.

### 2.3 Control-point density (control point)

The simulator's definition, which is **not** `1 / |sweep_deg|`: for control point
`i`, count every control point of the beam whose gantry angle is within ±0.5° of
it, and divide by the 1° window:

```
density(i) = #{ j : wrapped_diff(g_j, g_i) ≤ 0.5° } / 1°        CP/°
wrapped_diff(a, b) = min(|a − b|, 360 − |a − b|)     (raw angles, not unwrapped)
```

Two consequences, both intended:
- it stays finite at a stationary cluster, where `1 / sweep` blows up. A cluster of
  six control points at one angle reads as 6 CP/°. That is what the spikes in the
  screenshot show: the panel is mainly a cluster detector;
- it uses the **wrapped** angle, so the passes of a beam travelling more than 360°
  count together at the angles they share. That is the density at an angle, which
  is the question the panel answers.

The window is a constant `CP_DENSITY_WINDOW_DEG = 1.0`, the same as the simulator's,
so values compare one-to-one. A control-point quantity, drawn through the control
points (§2.1). O(n²) over control points, which is trivial for n ≤ a few hundred
and computed once per beam.

### 2.4 Aperture: area, perimeter, average leaf gap, complexity (control point)

New file `src/model/aperture.rs`, pure:

```rust
pub struct ApertureStats {
    pub area_mm2: f32,
    /// Edges formed by leaf tips: 2 × the summed width of the open strips.
    pub leaf_end_perimeter_mm: f32,
    /// Edges formed by leaf sides: along the travel axis, at the first and last
    /// open strip of each run and wherever neighbouring openings differ.
    pub leaf_side_perimeter_mm: f32,
    /// Width-weighted mean opening of the strips that are open, mm.
    pub mean_gap_mm: f32,
    pub open_strips: usize,
}

/// `None` when the control point carries no positions for a layer that covers
/// the field, or the layers are not coaxial.
pub fn aperture_stats(mlc: &RtMlcDefinition, cp: &RtControlPoint) -> Option<ApertureStats>;
```

Built on `RtMlcDefinition::strips()`, the decomposition the fluence integration
and the effective aperture drawing already share, so all three agree:

- per strip, the open interval is the **intersection** over layers of
  `[bank A tip, bank B tip]` (stacked layers sit in series: CLAUDE.md MLC
  invariant), then clipped to the jaws along the travel axis;
- strips are clipped to the jaws along the boundary axis (a strip partly inside
  keeps only its inside width). Which jaw pair is which follows
  `RtMlcLayer::travel_is_y`. A missing jaw pair (`None`) leaves that axis
  unbounded;
- an uncovered strip (`MlcStrip::is_uncovered`) is open across the full jaw
  opening;
- **area** = Σ width × open length;
- **leaf-end perimeter** = 2 × Σ width of open strips;
- **leaf-side perimeter** = the open length of the first and last strip when open,
  plus, at every boundary between neighbouring strips, the length of the symmetric
  difference of their open intervals (`len₁ + len₂ − 2·overlap`). A run that ends
  next to a closed strip gets its edge through the symmetric difference, so
  disjoint open regions are handled without special cases. This is exactly
  `calculateApertureEdgePerimeters`;
- **mean gap** = area / Σ width of open strips: the simulator's
  `calculateAverageLeafGap`. Closed pairs are **excluded**, the usual "average leaf
  pair opening" convention. Otherwise they would drag the mean towards zero and the
  curve would track the jaw size instead. "Open" means length > 0 (the simulator's
  test); a 0.01 mm floor would keep rounding noise out, but would break
  comparability for little gain.

**Complexity (Younge)**, per control point: `leaf_side_perimeter / area` (mm⁻¹),
`None` for a closed aperture. Leaf ends are excluded (the simulator's
`EDGE_COMPLEXITY_C1 = 0`, `C2 = 1`). For the beam, the summary line shows the
mean over control points, each weighted by the meterset of the segment starting
there (§0).

**Jaws: a deliberate difference.** The simulator ignores the jaws entirely, so a
leaf pair left open under a closed Y jaw counts towards its area, gap and
perimeter. We clip, because the jaws are part of the aperture: the fluence
integration and the aperture drawing already treat it that way, and the three
must agree. On plans whose TPS closes the leaves outside the jaws (most), the
numbers match. Where they don't, ours are the physically delivered aperture. The
panel tooltip says "clipped to the jaws". The verification (§7) compares one
plan of each kind against the simulator.

Non-coaxial layers (MLCX + MLCY) give `None` with a note: the strip decomposition
does not cover them, and the fluence integrator refuses them for the same reason.

`BeamDynamics` gains `apertures: Vec<Option<ApertureStats>>`, **one per control
point** (n entries, where segments has n − 1), plus `max_mean_gap_mm` and
`max_complexity` for scaling.

### 2.5 MIsport (control point)

The simulator's `calculateModulationIndex`, labelled there as "adapted from Li &
Xing, 2013" (SPORT, Med Phys 40(5) 050701). The label in our UI says
"MIsport" with a tooltip giving the formula below, not a claim to the paper's
exact form. For control point `S`, over a window of `K` neighbours on each side:

```
K = max(1, ceil(0.03 · n_cp))

MI(S) = Σ_{k = −K..K, k ≠ 0, 0 ≤ S+k < n_cp}
          L(S, S+k) · (1 + 0.001 · Δcoll(S, S+k)) · MUdeg(S, S+k)

L(a, b)     = Σ over effective leaf positions |pos_a − pos_b|          mm
Δcoll(a, b) = |coll_a − coll_b|, wrapped to ≤ 180°                     °
MUdeg(a, b) = ΔMU / Δg  if Δg > 0.001°,  else 0                        MU/°
ΔMU         = |cmw_a − cmw_b| · beam meterset
Δg          = wrapped_diff(g_a, g_b)          (raw angles, ≤ 180°)
```

- **Effective positions** are the per-strip intersection of §2.4 (bank A max,
  bank B min across layers), so a stacked MLC gives one value, as in the
  simulator. Not clipped to the jaws here: MIsport measures leaf motion, not
  aperture.
- **ΔMU** comes from `SegmentMeterset` (summing the segments between `a` and `b`),
  not from re-reading the cumulative weights. It is the same number whenever the
  weights are present, and it follows the fallback ladder when they are not.
  Without a BeamMeterset it is a fraction of the beam, and the panel says so in
  its unit, as the meterset panel does.
- **Stationary neighbours contribute 0** (`MUdeg = 0`), which is the simulator's
  rule. Leaf motion during a stationary cluster is therefore invisible to MIsport;
  the CP-density panel is what shows those clusters.
- **Truncated windows**: within `K` of either end the window is one-sided. The
  simulator only drops the first and last control point from its plot. We draw
  nothing for the first and last `K` (the curve starts and ends there), since a
  half window is a different quantity.
- Units: mm·MU/°. The magnitude depends on the number of leaves and on K, so it
  compares beams of the same machine and similar control-point counts, not across
  machines. Say so in the tooltip.

### 2.6 Panels

`DynamicsSettings` gains `show_collimator`, `show_cp_density`, `show_leaf_gap`,
`show_complexity`, `show_misport` (off by default, so the linear view opens as it
does today). Seven panels stacked
linearly is too many for one window, which is part of why the polar grid exists. In linear
they stack as now; the window's default size is unchanged and the checkboxes cut
back.

`build_panels` already builds view-independent `Panel`s; it gains the five new
ones. Both views draw from the same `Vec<Panel>`.

## 3. Code layout

`src/ui/mlc_dynamics.rs` is 1150 lines; polar would push it past 1800. Split it
into a module directory, with no behaviour change in the split commit:

```
src/ui/mlc_dynamics/
  mod.rs       settings, cache, window(), body(), options_row, summary, notes,
               Panel/Series, build_panels, tooltip
  linear.rs    PlotX, draw_plot → draw_linear, draw_panel, x ticks (+ existing tests)
  polar.rs     grid_layout, polar mapping, draw_polar, hit test (+ tests)
  axis.rs      nice_step, decimals_for, angle_step (shared)
```

Both `draw_linear` and `draw_polar` take `(ui, rect, &[Panel], d, selected_cp)`
and return `(hovered_seg, clicked_cp)`. `body` calls the tooltip once, for
whichever view drew.

## 4. Part C — delivery-time model (separate change)

Today every per-second figure assumes the beam runs at the full dose rate, which
gives a *bound*. A segment's real duration is set by whichever axis is slowest.
The simulator's model (`calculateSegmentTimes`, README §4.2), which C adopts:

```
t_dose  = ΔMU / (DoseRateSet / 60)
t_axis  = time to cover the segment's distance under v_max and a_max, with the
          velocity continuous across segments (forward/backward pass over all
          segments, then t = 2·d / (v_in + v_out): calculateContinuousMoveTimesForDistances)
t       = max(t_gantry, t_mlc, t_coll, t_dose) + per-segment overhead
dose rate    = ΔMU / t · 60        gantry speed = Δg / t      (etc.)
```

- `t_mlc` is the max over leaves of that leaf's own continuous-motion time,
  using effective (intersected) positions.
- **DoseRateSet (300A,0115)** per control point, falling back to the beam's
  first value and then the user setting. It is not parsed today: add it to
  `dicomhelper::rt::plan` and `RtControlPoint`.
- Each segment records its **limiting component** (dose rate / gantry / MLC /
  collimator). In polar, the speed panels shade the wedge of every segment their
  axis limits (the simulator's tinted sectors); the tooltip names it.
- Machine limits become settings next to the dose rate, with the simulator's two
  presets, labelled nominal:

  | | gantry °/s | °/s² | MLC mm/s | mm/s² | coll °/s | °/s² |
  |---|---|---|---|---|---|---|
  | C-arm (TrueBeam-like, its "TDS") | 6 | 4.8 | 25 | 25 | 9 | 9 |
  | Ring (Halcyon-like, its "RDS") | 12 | 12 | 50 | 50 | 9 | 9 |

  Plan-36 left out a leaf-speed line because the figure spans 25–65 mm/s
  across MLCs; here it is a required input, so it must be editable and visibly
  assumed.
- The existing gantry acceleration curve (`gantry_speed_profile`) is replaced by
  this continuous-velocity solution rather than kept alongside it.
- With limits known, speed panels can be scaled to the limit (§1.1), and the
  simulator's **Local MIt** (Park et al. 2014, which needs speeds and
  accelerations in time) becomes possible as a follow-up.
- A `Time model: dose rate only | axis-limited` selector. Dose rate only keeps
  today's numbers and meaning.
- With axis-limited on: a **Dose rate** panel (MU/min, segment steps), a
  "limited by" field in the tooltip (dose rate / gantry / leaf X1 / collimator),
  and the summary's `≥ N s` becomes `≈ N s`.
- The gantry acceleration curve then takes the modelled speeds as its plateaus.

Its own plan section and tests when it starts; listed here so A and B don't paint
it into a corner (the `BeamDynamics` time methods stay the single place that maps
meterset to seconds).

## 5. Tests (machine-independent, no fixtures)

Using the `pub(crate)` beam builders from `rt_plan.rs`'s test module, as plan-36 does.

`model/aperture.rs`:
- a rectangular field (all pairs at ±a, jaws wider): area, perimeter and mean gap
  exact;
- jaws narrower than the leaves clip both area and perimeter;
- a closed pair in the middle splits the aperture into two regions: perimeter
  counts both; mean gap excludes the closed pair;
- a staircase aperture: horizontal edges equal the symmetric difference;
- dual-layer with half-leaf stagger: the intersection, not the union (a layer
  parked wide open changes nothing, as `a_second_layer_parked_wide_open_is_a_no_op`);
- non-coaxial layers give `None`;
- complexity of a w (travel) × h (boundary) rectangle is `2w / (w·h) = 2/h`
  (leaf sides only): the leaf ends do not count;
- a leaf pair open under a closed jaw contributes nothing (the jaw difference
  from §2.4, written as a test so it stays deliberate).

`model/mlc_dynamics.rs`:
- collimator sweep wraps the short way (350° → 10° is +20°, not −340°);
- `apertures.len() == control_points.len()`;
- CP density: evenly spaced 2° control points give 1 CP/°; a cluster of 6 at one
  angle gives 6 at each of them; a 0/360 seam does not split a cluster;
- MIsport: hand-computed value for a 5-CP beam with K = 1; a stationary neighbour
  contributes 0; the first and last K control points are `None`; a collimator
  change of 100° scales the term by exactly 1.1;
- beam-summary weighting: each control point weighted by the segment that starts
  there; the last control point weighs 0.

`ui/mlc_dynamics/polar.rs`:
- angle mapping: 0° up, 90° right, 180° down; an unwrapped 450° lands on 90°;
- radius: v = 0 on the hole's rim, v = top on the outer ring;
- `grid_layout`: 1, 4, 7 panels in wide, tall and square rects; cells square and
  inside the rect;
- hit test: a single 0→360 arc finds the right segment across the 0/360 seam; a
  360+ arc picks the segment whose radius is nearest; an angle outside a partial
  arc finds nothing.

## 6. Documentation

`doc/viewers.md`, Beam dynamics subsection: the polar view (orientation, the inner
hole, why it draws no filled areas, the covered-arc wedge), the new panels and
their definitions (mean gap excludes closed pairs; complexity = perimeter / area),
and that aperture metrics are drawn through the control points while everything
else is stepped per segment.

## 7. Verification

`cargo build`, `cargo clippy --workspace --all-targets`, `cargo test --workspace`,
then manually (datasets via `find-test-data`):

1. **Full VMAT arc**, polar: 0° at top, 90° right; the steps follow the arc; the
   selected control point's radial line moves when scrolling the MLC canvas;
   clicking a cell selects that segment, the same one linear would.
2. **Partial arc** (e.g. 181→ 30°): the covered wedge is visible, the empty part
   is not drawn as zero, and start/end ticks sit at the arc ends.
3. **Two-arc or >360° beam**: hovering the overlap picks the segment nearest the
   cursor's radius; the "reverses" note is shown.
4. **Static IMRT beam**: Polar is disabled with its tooltip; the view is linear.
5. **Dual-layer plan**: two leaf-speed series in both views; leaf gap and
   complexity use the intersection of the two layers; mean gap is plausible against
   the aperture drawn on the canvas at the same control point.
6. **Collimator static** (most plans): the caption, not a flat line.
6a. **Against the simulator**: open the same plan in `RP_Delivery_Simulator.html`.
   For a plan whose leaves are closed outside the jaws, the per-beam avg leaf gap,
   complexity and the MIsport, CP density and collimator curves match. For a plan
   with leaves open under the jaws, gap and complexity differ, in the direction
   §2.4 predicts.
6b. **STAMP/SPORT-style plan** (stationary clusters): ticks on the outer ring at
   the cluster angles, CP-density spikes there, and hovering a tick lists the
   cluster's segments.
7. **Dose rate edited**: °/s panels change in both views; gap and complexity do not.
8. Resizing the window re-flows the grid; very small shows the caption, not a
   crash. All panels off shows "No panels selected." in both views.
9. Switch Linear ↔ Polar with a segment hovered and with the window at minimum
   size; no flicker or ratcheting width.

## 8. Effort

| Part | Estimate |
|---|---|
| Module split (§3) | 0.25 d |
| Polar drawing, layout, hit test, tests (§1) | 2–2.5 d |
| Collimator speed, CP density, stationary-cluster ticks (§1.2, §2.2, §2.3) | 0.75 d |
| Aperture stats, gap + complexity panels, tests (§2.4) | 1.5 d |
| MIsport (§2.5) | 0.5 d |
| Docs + manual test round, incl. comparison with the simulator | 0.75 d |
| **A + B** | **≈ 6 d** |
| C: DoseRateSet parsing, continuous-velocity time model, dose-rate panel, limiting-axis shading | 2–2.5 d, separately |

## 9. Deliberately not in this change

- **Stationary-cluster value strips** outside the ring (the faint boxes in the
  reference image are the simulator's "STAMP mini plots", one strip per cluster
  showing the metric over the cluster's control points). About a day; the ticks
  and the tooltip cover the need first.
- **Local MIt** (needs Part C's time-based speeds and accelerations) and **MCSv**
  (the simulator documents its version as a simplified, code-driven variant).
- **Couch or collision markers** on the polar chart.
- A polar chart in the MPR viewer's MLC pane.
