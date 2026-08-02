# plan-19 — MLC fluence map and plan-complexity tools

Turn the standalone MLC viewer into a fluence and plan-complexity workbench:
compute the meterset fluence from the leaf/jaw apertures and per-control-point
meterset weights, then hang the evaluation tools off it — 1-D profiles, gamma
analysis, and the modulation-complexity metrics.

Scope note: this lives in the **standalone MLC viewer dialog**
(`src/ui/mlc_view.rs`, opened from the tree). The MPR viewer's
`info_pane/mlc_pane.rs` is deliberately *not* a target — it is a small sidebar
pane sharing one primitive (`paint_mlc_aperture`), it has no room for tools, and
its job is showing the aperture against the anatomy. The shared primitive is
untouched by this work, so that pane could pick up the fluence layer later as a
one-line draw-order change if it ever wants it.

## 1. Feasibility

Yes — an *aperture-weighted meterset fluence* is fully derivable from an RT Plan.
It is the standard first-order quantity used by MLC/VMAT QA tools, and it is what
"MLC fluence" means in TPS and portal-dosimetry contexts.

**What it is:** for every point in the isocentre plane, the meterset (MU) that
passed through the collimator opening at that point, accumulated over the beam.

**What it is not** — state this in the UI, not just here:

- Not dose. No patient, no scatter, no depth, no inverse-square, no beam
  divergence past the isocentre plane.
- No head scatter, flattening filter, or off-axis softening — the open-field
  profile is assumed flat.
- No penumbra, no rounded-leaf-tip / dosimetric-leaf-gap offset, and no
  tongue-and-groove, unless we opt into the modelling in §10.
- For an arc it is an **integrated** map: the sum over all gantry angles
  projected onto one BEV plane. Useful for QA and for seeing where the beam
  spent its MU; physically it is not a deliverable field.

Everything needed is already in the objects we parse, except the weights.

## 2. Missing input: meterset weights

`RtControlPoint` currently carries geometry only. Fluence needs *how much beam*
was on between control points. Add, with this fallback ladder:

1. **CumulativeMetersetWeight (300A,0134)** per control point, normalised by
   **FinalCumulativeMetersetWeight (300A,010E)** on the beam. This is the
   authoritative source and is present in essentially every treatable plan.
   Multiply by **BeamMeterset (300A,0086)** — found in
   FractionGroupSequence → ReferencedBeamSequence, keyed by ReferencedBeamNumber
   — to get MU. Note `parse_rtplan` currently only walks BeamSequence; the
   fraction groups are at the top level of the same object, so this is a second
   pass that builds `beam_number -> (meterset, beam_dose, fractions)` and
   attaches it to each `RtPlanBeam`. `parse_dose_reference_overview` already
   walks that sequence and can be read as a template.
2. **BeamMeterset absent** → weights stay relative; the map is in *fraction of
   beam meterset* and the UI labels the unit accordingly.
3. **CumulativeMetersetWeight absent** → fall back to
   **CumulativeDoseReferenceCoefficient (300A,010C)** in the control point's
   ReferencedDoseReferenceSequence (already parsed for the DoseReference viewer),
   which is a monotone per-CP dose weight and serves the same role.
4. **Nothing available** → uniform weight per segment, `warn!`, and a banner in
   the UI saying the weighting is assumed uniform. Per the repo convention,
   missing attributes degrade, they do not panic.

Model changes:

```rust
// rt_plan.rs
pub struct RtControlPoint {
    …
    /// CumulativeMetersetWeight (300A,0134), raw.
    pub cumulative_meterset_weight: Option<f32>,
    /// Largest CumulativeDoseReferenceCoefficient (300A,010C) at this CP.
    pub cumulative_dose_ref_coeff: Option<f32>,
}

pub struct RtPlanBeam {
    …
    /// FinalCumulativeMetersetWeight (300A,010E).
    pub final_cumulative_meterset_weight: Option<f32>,
    /// BeamMeterset (300A,0086) from the fraction group, in MU.
    pub beam_meterset: Option<f32>,
    /// BeamDose (300A,0084) per fraction, Gy, and NumberOfFractionsPlanned.
    pub beam_dose_gy: Option<f32>,
    pub fractions: Option<i32>,
}

/// Resolves the fallback ladder once, so no caller re-implements it.
/// Returns the meterset delivered in each segment `i → i+1`, plus the unit.
impl RtPlanBeam {
    pub fn segment_meterset(&self) -> (Vec<f32>, FluenceUnit);
}
```

Adding fields breaks the `beam()` test constructor in `rt_plan.rs` — update it in
the same commit.

## 3. The integration model

Work in the **beam limiting device (BLD) frame**: `u` = leaf-travel axis,
`v` = leaf-boundary axis (swapped for `MLCY`). DICOM leaf and jaw positions are
already projected to the isocentre plane, so no SAD scaling is needed.

For segment `i → i+1` the delivered meterset is
`ΔM_i = M_beam · (w_{i+1} − w_i) / w_final`, and leaves are assumed to move
**linearly in meterset** across the segment — which is exactly what dynamic
delivery specifies, and is trivially true for step-and-shoot where both ends of
a weighted segment share the same aperture.

Do **not** use the trapezoid rule (half the MU at each endpoint aperture). It is
correct for step-and-shoot and badly wrong for sliding-window, where a narrow
window sweeping across the field must produce a broad, flat fluence but trapezoid
produces two thin bands.

Instead integrate **analytically**, per leaf pair, per segment. For leaf pair `k`
with bank-A tip travelling `a₀ → a₁` and bank-B tip `b₀ → b₁` over `t ∈ [0,1]`:

```
a(t) = a₀ + (a₁ − a₀)·t          b(t) = b₀ + (b₁ − b₀)·t
```

A point `u` is open exactly while `a(t) < u < b(t)`. Each inequality is linear in
`t`, so each defines a half-line (or the whole line / empty set when the leaf is
stationary). Intersect the two with `[0,1]`; the length of the result is the
**open fraction** `f_k(u) ∈ [0,1]`, and the segment contributes `ΔM_i · f_k(u)`.

This is exact for both delivery styles, costs a handful of flops per (leaf, column),
and needs no sub-stepping. Worked check, used as a unit test: bank A sweeping
−50 → +50 with bank B at a constant 10 mm lead gives
`f(u) = (u+50)/100 − (u+40)/100 = 0.1` for every interior `u` — a flat 10 %
fluence, which is the textbook sliding-window answer.

Accumulation over the grid:

- Grid in BLD mm, default **1 mm** spacing (0.5 mm selectable), extent = union of
  the jaw extent and the MLC leaf-boundary extent, padded ~10 mm, rounded out.
- For each leaf pair, compute the **fractional `v`-overlap** of each grid row with
  `[b_k, b_{k+1}]` rather than a pixel-centre test — leaf widths (2.5/5/10 mm) do
  not align with the grid, and centre-testing produces visible banding at leaf
  boundaries.
- Along `u`, integrate `f_k` across each pixel's width rather than sampling its
  centre. **Corrected during implementation:** centre-sampling looked adequate on
  the assumption that `f` is piecewise linear, but a *stationary* leaf tip puts a
  step discontinuity in the middle of the edge pixel, so each aperture edge loses
  half a pixel. That is ~1 % on an 80 mm field and ~20 % on a 5 mm gap — precisely
  the small apertures whose behaviour is being judged. The exact fix is cheap: the
  breakpoints of `f(u)` are exactly the four leaf-tip positions `a₀, a₁, b₀, b₁`,
  so splitting the pixel at whichever of them falls inside and applying the
  *midpoint* rule to each piece is exact (midpoints, not endpoints, so a step
  landing on a split point is not straddled). Interior pixels cost one evaluation,
  the same as centre-sampling. See `open_average`.
- **Jaws** multiply in as a separable coverage fraction per axis (jaw edges are
  axis-aligned in BLD), so partially covered pixels are handled analytically too.
  Use the current CP's jaws, falling back to the first CP that has them —
  matching what `draw_mlc_canvas` already does. Jaws are resolved per segment (for
  dynamic-jaw machines) but deduplicated, since they are normally static.
- Region outside the MLC's leaf-boundary span but inside the jaws is open jaw
  field; include it (some plans have Y jaws wider than the MLC). **Only where a
  jaw actually bounds that strip**: with no jaw on an axis its extent is undefined,
  and treating it as open floods the whole grid margin with the full meterset.

### Collimator rotation

Accumulate in the BLD frame of the first control point in the range.

- **Fast path** (the normal case): the collimator angle is constant across the
  range → accumulate directly, and rotate only at *display* time, reusing the
  existing `apply_collimator` checkbox and `to_screen_bld`.
- **Rotated path**: if the angle varies by more than 0.1°, composite each CP's
  contribution into the reference frame with a bilinear resample. Guard it behind
  the same check so we never pay for it on ordinary plans, and surface a note in
  the UI that the map is expressed in CP 1's collimator frame.

Do the fast path first; the rotated path is a self-contained follow-up step.

## 4. Model API

New `src/model/fluence.rs`, pure and UI-independent, re-exported from
`model/mod.rs`. Keeping the computation out of `src/ui/` is what makes all of it
unit-testable without any DICOM fixture, per the machine-independent-test rule —
that applies to the gamma engine and the complexity metrics just as much as to
the fluence itself.

```rust
/// An explicit grid, so two maps that are to be compared can be forced onto a
/// common lattice even when their jaw extents differ.
#[derive(Clone, Copy, PartialEq)]
pub struct FluenceGrid {
    pub origin_mm: [f32; 2],   // BLD mm of pixel (0,0) centre
    pub spacing_mm: f32,
    pub nx: usize,             // along u (leaf travel)
    pub ny: usize,             // along v (leaf boundaries)
}

pub struct FluenceMap {
    pub grid: FluenceGrid,
    /// [ny, nx], row-major.
    pub data: Vec<f32>,
    /// Collimator angle of the frame the map is expressed in.
    pub collimator_deg: f32,
    pub unit: FluenceUnit,     // Mu | FractionOfBeam
    pub max: f32,
}

pub struct FluenceOptions {
    pub spacing_mm: f32,          // 1.0 default
    pub leaf_transmission: f32,   // 0.0 default; ~0.017 when enabled
    pub leaf_tip_offset_mm: f32,  // 0.0 default; DLG/2 when enabled
    pub apply_jaws: bool,         // true
    /// None = derive from the beam; Some = force a common lattice.
    pub grid: Option<FluenceGrid>,
}

/// `range` selects the control points to integrate over (a single CP, a prefix,
/// or the whole beam). Returns None when the beam has no MLC or no leaf data.
pub fn compute_fluence(
    beam: &RtPlanBeam,
    range: RangeInclusive<usize>,
    opts: &FluenceOptions,
) -> Option<FluenceMap>;

impl FluenceMap {
    pub fn sample_mm(&self, u: f32, v: f32) -> Option<f32>;   // bilinear
    pub fn profile(&self, line: ProfileLine) -> Vec<(f32, f32)>; // (mm, value)
    pub fn stats(&self) -> FluenceStats;
    /// Resample onto another grid; needed to compare maps of different extent.
    pub fn resample_to(&self, grid: FluenceGrid) -> FluenceMap;
}
```

**Cost — measured, and the estimate below was wrong.** The first estimate
(`pairs × nx` per CP ≈ 4 M, "a few milliseconds") omitted that each leaf pair
spans several grid rows: at 1 mm with 5 mm leaves it is `pairs × rows × nx`
≈ 60 × 5 × 400 = 120 k per segment, ~22 M for a 178-CP arc. Measured on a release
build, a full VMAT arc took **194 ms at 1 mm** and **679 ms at 0.5 mm** — too slow
for a per-frame path and a visible hitch even once. Two structural fixes brought it
to **22 ms / 80 ms** (8.8×), on 8 cores:

1. **Narrow the inner loop to the span the leaves sweep.** Rewrite
   `f + τ(1−f)` as `τ + (1−τ)·f`: the flat τ floor is the only reason a closed
   pixel matters, so with transmission off — the default — everything outside
   `[min(a₀,a₁), max(b₀,b₁)]` is skipped entirely.
2. **Parallelise over boundary rows** with `par_chunks_mut`. Accumulate into a
   boundary-major scratch buffer so rows are contiguous and independent; for an X
   MLC that is already the storage layout, for a Y MLC it is the transpose and gets
   folded back afterwards. One physics path either way — worth the scratch buffer
   to avoid a second copy of the integration that could drift.

At 22 ms a whole beam this is bounded compute, not I/O, so it runs inline on the UI
thread behind a cache rather than going through a worker; the "never block the UI
thread" rule is about network and disk. Two consequences worth recording:

- A single incremental segment is ~0.1 ms, so forward scrolling in "up to CP" is
  free.
- Backward scrolling rebuilds the prefix from empty, averaging ~11 ms — inside a
  frame. A signed subtract-the-segment scheme was considered and is **not needed**;
  measuring first avoided that complexity and its f32 drift problem.

Gamma at 0.5 mm (§7) can still reach ~10⁸ operations and does get a worker.

## 5. Canvas: a layer stack, not a mode switch

The precedent is already in the tree: `mlc_pane.rs` paints a background texture
into the rect and then calls `paint_mlc_aperture` over it. The standalone viewer
does the same, so nothing about the existing geometry, zoom, or CP-scroll
changes and `paint_mlc_aperture` stays untouched.

Draw order inside `draw_mlc_canvas`:

1. Background fill (existing).
2. **Fluence texture**, opaque, drawn as a quad in BLD space. When the collimator
   is applied it is a rotated quad — four `to_screen_bld` corners in an
   `egui::Mesh` with UVs, which is the same trick the gradient leaves already use.
3. **Gamma fail mask** (§7), when active: `γ > 1` pixels in translucent red.
4. **Aperture**, via `paint_mlc_aperture` with a new `LeafStyle::Wireframe` —
   stroke only, no fill, so the existing `outline_fill` does not wash out the map
   underneath. That is a third arm on an enum the two existing call sites already
   match on, not a rework.
5. **Profile crosshairs** (§6) with drag handles.
6. **Colour bar**, bottom-left, ~140×10 px with min/max labels — *painted*, not
   laid out, so it costs no layout width. The file's layout comment is explicit
   that widening the content ratchets the window open each frame; respect it.

A single `Fluence` checkbox in the header turns layers 2–3 on. Everything else
in the dialog keeps working exactly as now when it is off, which is what makes
this safe to ship incrementally.

**Where the controls go — corrected in review.** The first attempt put the whole
option set inline in the header strip: accumulation selector, two combo boxes, two
checkboxes and the statistics. That overflowed the ~466 px centre pane and
ratcheted the window wider every frame — exactly the failure the layout comment in
`draw_mlc_view` warns about, walked straight into. The strip now carries only the
toggle, the active mode name, a compact peak/area readout and an **Options…**
button; everything else lives in a sibling `egui::Window` (`options_window`,
opened from `MlcViewerDialog::show` at context level). The strip is additionally
wrapped in a hidden-scrollbar horizontal scroll area so that it clips rather than
grows. **Any later addition here belongs in that window, not the strip** — which
also resolves the space pressure that motivated the tabbed right pane in §9.

**Colormap.** Add `Colormap::Viridis` to `src/model/overlay.rs`. It is matched in
exactly one place (`Colormap::map`) and only ever constructed as `Wash` elsewhere,
so this is a one-arm change that also benefits the dose wash. Implement as ~16
anchor stops with linear interpolation — accurate to about 1/255 and far more
readable than a polynomial fit. Perceptual uniformity is the whole point here:
judging modulation means reading gradients by eye, and `Jet` actively lies about
them. Default the fluence layer to Viridis, keep Hot/Jet/Wash selectable.

**Normalisation while scrolling.** In "up to CP" mode the maximum grows as the
map fills in, so rescaling the colormap every frame makes it flicker. Normalise
to the **whole-beam maximum** by default, with an "auto-scale to current"
checkbox for people who want per-CP contrast. Compute the whole-beam max once,
when the beam is selected.

**Prefix caching.** Naively recomputing "up to CP *n*" while the user scrolls is
O(n²) over the beam. Keep the running map and the CP index it covers; stepping
forward one CP adds one segment in place, stepping backward or jumping resets.
Only then upload a new texture — a 400×400 RGBA upload every frame is otherwise
640 KB of churn for nothing. Scrolling the CP wheel then *animates the fluence
filling in*, which is the single most useful thing this view does.

## 6. Profiles

Two draggable lines, horizontal and vertical, defaulting to the isocentre; the
plot sits below the canvas in a vertical split of the centre pane (~30 % height,
collapsible). X axis is mm along the line in BLD, Y is MU.

- Drag the handles on the canvas, or arrow-key to step one pixel; the readout
  shows the value at the crosshair intersection.
- When a comparison reference is loaded (§7) the plot overlays **both** curves
  plus their difference. That is where profiles earn their place — a 1-D cut
  through a disagreement is how you find out *why* the gamma failed.
- An arbitrary two-point line is a natural extension but orthogonal lines cover
  almost every use; leave it out of v1.

**Plotting.** No `egui_plot` dependency exists and none is needed:
`dvh_pane.rs::draw_dvh_plot` already hand-paints axes, gridlines, curves, a hover
crosshair and a tooltip with `egui::Painter`. Copying that structure for one more
plot is fine. If a **third** hand-painted plot appears (the gamma histogram in §7
is a bar chart, which is close), extract a shared `src/ui/plot.rs` — axes,
polyline, hover crosshair — and migrate the DVH pane onto it. Two similar-looking
plots is a coincidence; three is duplication that will drift.

## 7. Gamma analysis — needs a reference

Gamma compares an **evaluated** distribution against a **reference**. One plan
yields one map, so the honest first question is what we are comparing to. The
engine should be generic over two `FluenceMap`s; the value is in what we can feed
it:

**(a) Beam vs beam, same plan.** Free, but rarely meaningful — mostly useful for
checking symmetry between opposed fields. Ship it because it costs nothing once
the engine exists, not because it is the point.

**(b) Plan vs plan — the one to build first.** Compare the same beam across two
RT Plan instances: original vs re-optimised, pre- vs post-adaptive, or a plan as
exported by the TPS vs the copy that came back from the R&V system. That last
case is a genuine QA workflow and sits squarely in what a DICOM *browser* is for
— the app already has a diff viewer and can open two instances. Needs **no new
parsing at all**, only a second `RtPlan` in the dialog and a beam-matching UI.

**(c) Measured vs computed — the highest value, the most work.** Import a DICOM
**RT Image** (integrated EPID / portal dosimetry frame) and gamma it against the
computed fluence. RTIMAGE carries `RTImagePosition`, `ImagePlanePixelSpacing`,
`RTImageSID` and `RadiationMachineSAD`, which is enough to back-project the
detector plane to the isocentre plane by `SAD/SID`. The catch is normalisation:
EPID values are not MU, so this needs an explicit normalisation mode (to max, or
to a user-picked point/region) and honest labelling. Phase this after (b).

Do not present a gamma number until the user has chosen a reference. An empty
gamma tab that says "select a reference distribution" is correct; one that
silently compares a map to itself and reports 100 % is a trap.

### Engine

```rust
pub struct GammaCriteria {
    pub dose_pct: f32,          // 3.0 / 2.0
    pub dta_mm: f32,            // 3.0 / 2.0
    pub local: bool,            // local vs global normalisation
    pub threshold_pct: f32,     // 10.0 — suppress the low-fluence tail
    pub normalisation: Normalisation, // Absolute | ToMax
}

pub struct GammaResult {
    pub gamma: FluenceMap,      // γ per pixel, NaN below threshold
    pub passing_rate: f32,      // GPR over evaluated pixels
    pub mean_gamma: f32,
    pub max_gamma: f32,
    pub evaluated: usize,       // pixels above threshold
    pub histogram: Vec<u32>,    // γ binned 0..2+
}

pub fn gamma(eval: &FluenceMap, reference: &FluenceMap, c: &GammaCriteria)
    -> Result<GammaResult, GammaError>;   // Err on incompatible grids
```

`γ(r_e) = min over reference points r_r of √( |r_e−r_r|²/DTA² + (D_e−D_r)²/ΔD² )`,
searched over a radius of ~1.5 × DTA.

Details that decide whether the number is trustworthy:

- **The threshold is not optional.** Without a low-dose cutoff (10 % of max by
  convention) the near-zero tails dominate the pixel count and GPR becomes
  meaningless — it will read high and mean nothing.
- **Local vs global** must be a visible toggle, not a buried default, and the
  chosen mode must appear in the reported figure ("GPR 97.2 % @ 3 %/3 mm global,
  10 % threshold"). A local-gamma GPR and a global-gamma GPR are different
  numbers and quoting one as the other is the classic way to mislead.
- **Supersample the reference** ×3 bilinearly inside the search window. On a
  1 mm grid with a 3 mm DTA, grid quantisation alone inflates γ near the
  criterion boundary; this is the standard fix and it is cheap.
- **Common grid.** Both maps must share a lattice. `FluenceOptions::grid` exists
  for exactly this — compute the pair on the union grid, or `resample_to` the
  reference. Return `Err` rather than silently comparing misaligned maps.
- **Absolute vs normalised** comparison is a real choice: for plan-vs-plan
  verification absolute MU is the meaningful one; for measured-vs-computed you
  normalise. Expose both.

Cost: a 400×400 grid with a 5 px search radius and ×3 supersampling is ~10⁸
operations — around a second single-threaded. This one goes to a worker thread
with a `TaskResult`, per the architecture rule, with the existing spinner
pattern. Everything else in this plan stays inline.

Display: the γ map as its own layer with a diverging colormap centred at γ = 1
(blue below, red above), the fail mask over the fluence, GPR and friends in the
tool pane, and the γ histogram as a small bar plot beside them.

## 8. Complexity metrics

All of these fall out of the same per-segment loop as the fluence, so it is one
extra pass over data we already have — the cheapest high-value phase in this
plan. New `src/model/complexity.rs`.

**MCS — Modulation Complexity Score** (McNiven, Sharpe, Purdy, *Med Phys*
37(2):505–515, 2010). Per segment `s`, over the leaf pairs actually in use
(pairs closed or fully behind the jaws in every segment are excluded — including
them inflates the score):

- *Leaf Sequence Variability*, per bank, with `pos_range` the spread of that
  bank's leaf positions within the segment:

  `LSV_bank = Σ_{n=1..N−1} ( pos_range − |pos_n − pos_{n+1}| ) / ( (N−1) · pos_range )`

  `LSV_s = LSV_A · LSV_B`. Guard `pos_range == 0` (a perfectly rectangular
  segment) as `LSV = 1`, i.e. maximally simple.

- *Aperture Area Variability*, normalising the segment's aperture by the union
  aperture formed from each leaf pair's widest opening anywhere in the beam:

  `AAV_s = Σ_n (pos_B,n − pos_A,n) / Σ_n max_{s'} (pos_B,n − pos_A,n)`

- `MCS_beam = Σ_s ( AAV_s · LSV_s · MU_s / MU_beam )`, and the plan value is the
  MU-weighted mean over beams.

Range 0–1; **lower means more modulated** and harder to deliver accurately.

For arcs use **MCS_v** (Masi et al., *Med Phys* 40(7):071718, 2013), which forms
a segment from each control-point *pair* and averages LSV and AAV over the two
endpoints, weighted by that segment's MU fraction. Our integration already loops
`i → i+1` with `ΔM_i`, so MCS_v drops straight out of the same loop; pick the
form by `beam.gantry_trajectory().is_arc()`, which already exists.
**Verify both formulations against the papers before implementing** — a published
index that we get subtly wrong is worse than not showing one.

Do **not** ship pass/fail thresholds for MCS. Literature values are site-,
machine- and TPS-specific; show the number, the beam-by-beam breakdown, and at
most an explicitly-labelled indicative band.

Ship these alongside it, since they come from the same loop and physicists read
them together:

- **MU/Gy** (`beam_meterset / beam_dose_gy`) — the classic modulation factor.
- **Mean aperture area** and **mean leaf gap**, MU-weighted.
- **Small-aperture fraction** — the fraction of MU delivered through gaps below
  5 mm and below 10 mm. A direct deliverability-risk indicator and the one most
  likely to explain a bad gamma.
- **Leaf speed** in mm/° for arcs (mm/s additionally when `DoseRateSet`
  (300A,0115) makes the timing derivable), flagging leaves over a settable limit.
- **Total leaf travel** per bank.

## 9. Layout

The current three fixed sub-rects will not hold this. Keep the structure — it
exists to stop the window ratcheting wider — and change what goes in them:

- **Left pane** — the beam table, plus **MCS**, **MU** and **MU/Gy** columns.
  Being able to scan a plan and see which beam is the modulated one, before
  opening anything, is a large win for two columns of work.
- **Centre pane** — vertical split: control strip / canvas (§5) / profile plot
  (§6, collapsible).
- **Right pane** — **tabbed**: `Leaves | Jaws | Fluence | Gamma | Complexity`.
  The first two are the tables that are already there, unchanged. Widen it from
  210 px to ~260 px when a tool tab is active. Check `src/ui/tab_strip.rs` for a
  reusable strip before hand-rolling one.

Dialog default size grows from 1080×640 to about 1280×760.

State on `MlcViewerDialog`:

```rust
show_fluence: bool,
fluence_accum: FluenceAccum,        // ThisCp | UpToCp | WholeBeam
fluence_opts: FluenceOptions,
fluence_colormap: Colormap,         // Viridis default
fluence_cache: Option<FluenceCache>, // map + texture + prefix CP index + key
tool_tab: ToolTab,
profile: Option<ProfileState>,       // u/v line positions, drag state
reference: Option<ReferenceSource>,  // beam | plan | imported image
gamma: Option<GammaResult>,
gamma_criteria: GammaCriteria,
complexity: Option<BeamComplexity>,  // cached per beam
```

`FluenceKey` = (beam index, resolved CP range, options, spacing) — recompute only
when it changes.

**Banners**, small italic in `TEXT_SECONDARY`, whenever: the weighting fell back
to uniform, the unit is relative rather than MU, the collimator varies across the
range, or a dual-layer MLC was detected (§12).

## 10. Optional fluence refinements (off by default)

1. **Leaf transmission** — `f + τ·(1−f)`, τ ≈ 1.7 %, machine-dependent. One line
   in the accumulation; makes closed regions read realistically.
2. **Rounded leaf tip / dosimetric leaf gap** — shift each tip outward by
   `DLG/2` (≈ 0.5–1 mm) before integrating.
3. **Penumbra blur** — separable Gaussian, σ ≈ 2–3 mm, applied to the finished
   map. Display-only cosmetics; label it as such so nobody reads it as modelling,
   and exclude it from gamma unless the reference is measured.

Do not go further. Head scatter and off-axis ratios need machine commissioning
data we do not have, and would turn this into a dose engine.

## 11. Phases

Each phase ships standalone and is useful on its own.

**A — Fluence. ✅ Done.** Weights (§2), `model/fluence.rs` (§3–4),
`Colormap::Viridis`, `LeafStyle::Wireframe`, `src/ui/mlc_fluence.rs` (cache,
texture, controls, colour bar, hover readout), the canvas layer in
`draw_mlc_canvas`, and `doc/viewers.md`. 28 unit tests; `cargo clippy
--all-targets` clean.

Deviations from the plan as written, all recorded above: the travel-axis
integration had to be exact rather than centre-sampled (§3), the jaw-only strip
needs a bounding jaw (§3), and the cost estimate was an order of magnitude out and
drove a parallel restructure (§4). The stats block moved from the right pane into
the control strip — the right pane is only 210 px and the leaf table is wanted at
the same time as the map, so the tabbed right pane (§9) is deferred to whichever
later phase first needs the room.

**B — Complexity.** `model/complexity.rs` (§8), the Complexity tool tab, the new
beam-table columns. Cheapest phase, no new UI machinery beyond a table, and it
needs only phase A's weights — so it lands before the plotting work.

**C — Profiles.** Crosshairs, drag, the centre-pane vertical split, the profile
plot (§6). Extract `src/ui/plot.rs` here if the gamma histogram is coming.

**D — Gamma.** Engine + worker (§7), reference selector for beam-vs-beam and
plan-vs-plan, γ layer, fail mask, histogram, GPR readout.

**E — RT Image import.** Reference source (c), with back-projection and
normalisation. Separate plan document; it touches the backends, not just the UI.

## 12. Tests

Machine-independent, built from synthetic `RtPlanBeam` values — no fixture paths,
per the workflow rules. Everything below is unit-testable precisely because the
computation lives in `src/model/`.

Fluence:

- **Static open field**, one weighted segment: flat, equal to the beam MU inside
  the aperture, zero outside; integral equals `MU × area`.
- **Sliding window**: the §3 worked example — flat 10 % interior, edge ramps,
  total integral matching `ΔM × travel × gap-fraction`.
- **Step-and-shoot**, two disjoint apertures: weighted sum, each region carrying
  exactly its segment's MU.
- **Analytic vs brute force**: against a naive 200-sub-step sampler on a dynamic
  beam, agreeing to < 0.5 %.
- **Jaw clipping**, including the partial-coverage pixel at a jaw edge.
- **Leaf-boundary coverage**: a grid pitch that does not divide the leaf width
  still integrates to the exact total — no banding, no lost MU.
- **Weight fallbacks**: 300A,0134 missing → 300A,010C; both missing → uniform
  weights and the relative unit.
- **MLCY** is the transpose of the equivalent MLCX beam.
- Closed leaves → zero, and → `τ · MU` with transmission on.

Gamma:

- A map against **itself** → γ ≡ 0, GPR 100 %.
- A **uniform offset** of exactly the dose criterion → γ ≡ 1 at every evaluated
  pixel (the boundary case; verifies normalisation).
- A **pure shift** of exactly the DTA → γ ≡ 1.
- **Local vs global** on a map with a strong low-fluence region give *different*
  GPRs, in the expected direction.
- The **threshold** changes the evaluated-pixel count as expected.
- Incompatible grids → `Err`, never a silent comparison.

Complexity:

- A **single rectangular segment** → LSV = 1, AAV = 1, MCS = 1.
- A **checkerboard-ish leaf pattern** scores strictly below a smooth one.
- MCS is **invariant to beam MU scaling** and to a global aperture translation.
- Small-aperture fraction on a hand-built beam with known gaps.

GUI verification is manual, per the repo rules. Checklist: open a VMAT plan's MLC
viewer; enable Fluence and confirm the whole-beam map is smooth and centred on
the isocentre; scroll CPs in "up to CP" mode and watch it fill in monotonically
without the colour scale flickering; confirm the max MU matches BeamMeterset for
a whole-beam static field; drag both profile lines and check the readouts against
the hover tooltip; load a second copy of the same plan as the gamma reference and
confirm GPR is 100 % with γ ≡ 0; open a plan with no meterset weights and confirm
the uniform-weighting banner.

## 13. Known limitations to record

- **Dual-layer / stacked MLC** (e.g. Halcyon `MLCX1` + `MLCX2`): `parse_beam`
  keeps only one MLC device — it `break`s on the first match in the beam limiting
  device sequence, and the *last* match wins in the position sequence. A stacked
  MLC's fluence is the product of two layers and would be wrong. Detect two MLC
  devices and refuse the map with an explanatory label, rather than showing a
  plausible-looking wrong one.
- Electron applicators and block trays are ignored.
- Non-monotone cumulative meterset weight (a malformed plan) clamps to a zero
  increment with a `warn!`.
- Gamma here compares *fluence*, not dose. A fluence GPR is not a dose GPR and
  must not be quoted as one; the tool pane should say so next to the number.
