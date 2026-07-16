# Plan 14 — RT Dose selection for multi-dose RT bundles

## Context

An RT bundle assembled by [rt_bundle_worker.rs](../app/rt_bundle_worker.rs) can
contain **several RTDOSE instances** (`RtBundle.doses: Vec<RtDoseInfo>`) — e.g. one
`PLAN` composite dose plus one `BEAM` dose per treatment beam, or several plan
doses. Today the **View** button in
[rt_bundle_viewer.rs](../ui/rt_bundle_viewer.rs) (line ~147) always loads
`bundle.doses.first()` and nothing in the MPR viewer tells the user which dose is
displayed or lets them switch.

Multiple **PLAN** doses come in two very different flavours that must be told
apart:

- **Alternative doses** — same spatial extent, calculated with different
  algorithms (or on different grids). Showing one *or* the other is meaningful;
  summing them is almost always wrong.
- **Tiled doses** — several spatially restricted grids (e.g. one per target),
  often at higher resolution. Their composite (sum over disjoint regions) *is*
  the plan dose; summing is lossless and can happen automatically.

**Goal (user-confirmed requirements):**

1. A **dose selection dialog** reachable from the info pane, listing every dose in
   the bundle with a descriptive label, indicating which dose(s) are currently
   shown.
2. Label per dose: **Dose Summation Type**, **Dose Comment** (if available), and
   for summation type `BEAM` the **referenced beam number** from the Referenced
   RT Plan Sequence.
   *(Terminology note: the request said "Dose Type", but `BEAM`/`PLAN` are values
   of **Dose Summation Type** (3004,000A). Dose Type (3004,0004) is
   `PHYSICAL`/`EFFECTIVE` and is appended to the label only when present and not
   `PHYSICAL`.)*
3. Selection rules:
   - Multiple **BEAM** doses may be shown together.
   - **PLAN** doses: one at a time, *or* several summed.
   - Mixing **BEAM and PLAN**: one or the other, or everything summed.
   - Whenever more than one dose is displayed, the UI must **clearly indicate
     that a summed dose is shown**.
4. Multiple PLAN doses are classified by **spatial overlap**:
   - **No overlap in extent** (tiled doses) → summed **automatically**; the
     composite is the default view.
   - **Overlapping extents** (alternative doses) → ambiguous; **the user must
     decide** which dose(s) to display before a dose is shown.

## Key design decision — one overlay, computed sum

The entire dose pipeline assumes **exactly one visible dose overlay**; the first
visible entry of `MprViewer.overlays` is used by:

- slice rendering snapshot — [mod.rs:1125](../ui/mpr_viewer/mod.rs) (`find(|o| o.visible)`)
- DVH — [dvh_pane.rs:19](../ui/mpr_viewer/info_pane/dvh_pane.rs) (`position(|o| o.visible)`)
- isocenter dose sampling — [mod.rs:636](../ui/mpr_viewer/mod.rs)
- click-marker dose sampling — [viewport_render.rs:790](../ui/mpr_viewer/viewport_render.rs)
- dose wash pane — [dose_wash.rs:14](../ui/mpr_viewer/info_pane/dose_wash.rs)
- BEV beam-plane dose signature — [mod.rs:935-961](../ui/mpr_viewer/mod.rs)

Therefore "showing several doses in parallel" is implemented as a **voxel-wise
sum computed on a worker thread**, swapped in as the *single* dose overlay. This
is also the physically meaningful composite (beam doses sum to the plan dose;
disjoint tiles compose to the full plan dose), and DVH/BEV/sampling stay correct
with zero changes. True multi-wash compositing (N independent overlays blended
per pixel) is **out of scope** — it would touch every consumer above and produce
an unreadable wash anyway.

Consequences:

- 1 dose selected → that grid is the overlay, labelled with its own label.
- N > 1 selected → summed grid is the overlay, labelled `Sum of N doses` and
  badged in the UI (pane, sidebar, tab label).
- Any combination is allowed (BEAM+BEAM, PLAN+PLAN, BEAM+PLAN); warnings are
  shown for combinations that likely double-count dose (see topology below).

## PLAN dose topology — overlap classification

The discovery pass can classify doses **without loading pixel data**: the
geometry tags — Image Position (0020,0032), Image Orientation (0020,0037),
Frame of Reference UID (0020,0052), Rows/Columns/Number of Frames
(0028,0010/0011/0008), Pixel Spacing (0028,0030), and Grid Frame Offset Vector
(3004,000C) — all sort **before** the RTDOSE partial-read stop tag
`TAG_STOP_RTDOSE = (300C,0117)`, so
[rt_bundle_worker.rs](../app/rt_bundle_worker.rs) already reads them today.

From these, each dose gets a patient-space **AABB** (axis-aligned bounding box
of the oriented grid corners; voxel centres extended by half a spacing on every
side). Classification of the bundle's PLAN-family doses (`PLAN`, `MULTI_PLAN`,
`FRACTION` are treated alike; `BEAM` doses are exempt — they always overlap and
are always summable):

```rust
pub enum PlanDoseTopology {
    /// Zero or one PLAN dose — nothing to classify.
    Single,
    /// ≥ 2 PLAN doses, pairwise disjoint extents → auto-summable tiles.
    DisjointTiles,
    /// ≥ 2 PLAN doses with overlapping extents → user must decide.
    Overlapping,
}
```

Overlap test: two AABBs count as overlapping only when the intersection depth
along **every** axis exceeds half the larger of the two voxel spacings on that
axis — shared boundary planes and sub-voxel rounding do not trigger the
ambiguous path. Doses with **different Frame of Reference UIDs** are treated as
`Overlapping` (ambiguous) — they cannot be meaningfully auto-summed. Doses with
missing/degenerate geometry tags likewise classify conservatively as
`Overlapping`. Identical extents (all bounds equal within tolerance) are
remembered as a sub-flag so the dialog can hint "same region — likely
alternative calculations of the same dose".

Note the AABB is a conservative proxy for the oriented grid: for
non-axis-aligned IOPs it overestimates the extent and may classify borderline
tiled doses as overlapping. That errs on the side of asking the user, which is
acceptable; an OBB test can be added later if real data demands it.

### Resulting default (initial view) behaviour

When the user clicks **View** on a bundle:

| Bundle doses | Initial display |
| --- | --- |
| 1 dose (any type) | that dose (unchanged) |
| 1 PLAN dose + N BEAM doses | the PLAN dose |
| ≥ 2 PLAN doses, `DisjointTiles` | **automatic sum of all PLAN tiles**, badged `Σ` |
| ≥ 2 PLAN doses, `Overlapping` | **no dose loaded**; the selection dialog opens automatically with an explanatory line — the user decides |
| only BEAM doses (no PLAN) | first BEAM dose; dialog available to sum beams (see open question 4) |

For the `Overlapping` case in overlay mode the CT + RTSTRUCT load proceeds
normally underneath the dialog; in dose-only (primary) mode the tab shows a
centred hint "Select the dose(s) to display" until the user applies a choice.

## Changes

### 1. Model — beam number, extent, labels, topology ([src/model/rt_bundle.rs](../model/rt_bundle.rs))

- Add to `RtDoseInfo`:

  ```rust
  /// Referenced Beam Number (300C,0006) from ReferencedRTPlanSequence →
  /// ReferencedFractionGroupSequence → ReferencedBeamSequence. Present for
  /// DoseSummationType == BEAM; None otherwise / when absent.
  pub referenced_beam_number: Option<i32>,
  /// Frame of Reference UID (0020,0052); empty when absent.
  pub frame_of_reference_uid: String,
  /// Patient-space AABB of the dose grid (min, max in mm), derived from the
  /// geometry tags during discovery. None when geometry is missing/degenerate.
  pub extent_mm: Option<([f32; 3], [f32; 3])>,
  ```

- Add `impl RtDoseInfo { pub fn selection_label(&self) -> String }`:
  `"{summation_type}"` (fallback `"DOSE"`), `+ " — Beam {n}"` when
  `referenced_beam_number` is set, `+ " — {dose_comment}"` when non-empty,
  `+ " [{dose_type}]"` when `dose_type` is non-empty and ≠ `PHYSICAL`.
  Example: `BEAM — Beam 3 — Field 3 LAO`.
- Add `PlanDoseTopology` (see above) and a free function
  `classify_plan_doses(doses: &[RtDoseInfo]) -> PlanDoseTopology` implementing
  the pairwise AABB test with the half-spacing tolerance and the FoR /
  missing-geometry conservative rules. Also
  `fn extents_overlap(a: &RtDoseInfo, b: &RtDoseInfo) -> bool` reusable by the
  dialog for live warnings. Unit tests: disjoint tiles, shared-boundary tiles
  (not overlapping), identical extents, partial overlap, missing extent,
  differing FoR.
- Add a `DecodedDose` value type (in [src/model/overlay.rs](../model/overlay.rs)
  next to `OverlayLayer`):

  ```rust
  #[derive(Clone)]
  pub struct DecodedDose {
      pub volume: Arc<ImageVolume>,
      pub iop: [f32; 6],
      pub max_gy: f32,
  }
  ```

  Re-export the new items from [src/model/mod.rs](../model/mod.rs).

### 2. Worker — beam number + extent extraction ([src/app/rt_bundle_worker.rs](../app/rt_bundle_worker.rs))

- New tag consts: `TAG_REF_FRACTION_GROUP_SEQ = (300C,0022)`,
  `TAG_REF_BEAM_SEQ = (300C,0004)`, `TAG_REF_BEAM_NUMBER = (300C,0006)`,
  `TAG_FRAME_OF_REFERENCE = (0020,0052)`, plus the geometry tags (IPP, IOP,
  Rows, Columns, Number of Frames, Pixel Spacing, Grid Frame Offset Vector —
  same consts as [dose_worker.rs](../app/dose_worker.rs); duplicate the consts
  per the per-file convention).
- New helper `referenced_beam_number(obj) -> Option<i32>` walking
  `(300C,0002)` items → `(300C,0022)` items → `(300C,0004)` items →
  first `(300C,0006)`, lenient (missing levels → `None`, no panic).
- New helper `dose_extent_mm(obj) -> Option<([f32; 3], [f32; 3])>`: read IPP,
  IOP, dims, spacing, offset vector; compute the 8 oriented corner positions of
  the voxel-centre grid, pad by half a spacing, return the AABB. Missing or
  unparsable tags → `None` with a `debug!` log.
  All these tags are inside the existing partial read (stop tag `(300C,0117)`)
  — **no extra network read** is needed.
- Populate the new fields where `RtDoseInfo` is built (line ~455).
- Unit tests mirroring `plan_overview_yields_nested_rtstruct_uid`: nested beam
  number present → `Some(n)`; absent / partial nesting → `None`; extent from a
  synthetic axis-aligned and a rotated-IOP object.

### 3. Viewer state ([src/ui/mpr_viewer/mod.rs](../ui/mpr_viewer/mod.rs), [types.rs](../ui/mpr_viewer/types.rs))

New state on `MprViewer` (initialised empty/None in `new()`, reset in the same
places `rt_bundle_info` is):

```rust
pub struct RtDoseSelection {
    /// All doses of the bundle, in worker order (stable; never reordered).
    pub available: Vec<RtDoseInfo>,
    /// Parallel to `available` — doses currently displayed. All-false while
    /// the ambiguous case awaits a user decision.
    pub shown: Vec<bool>,
    /// Parallel to `available` — dialog checkbox staging.
    pub staged: Vec<bool>,
    /// Topology of the bundle's PLAN doses (computed once at tab open).
    pub topology: PlanDoseTopology,
    pub dialog_open: bool,
    /// Set while the worker recomputes; shows a spinner, disables Apply.
    pub loading: bool,
    /// True when the tab was opened dose-only (dose is the primary volume,
    /// no CT base / RTSTRUCT).
    pub as_primary: bool,
    /// Indices into `available` staged for application; drained by tabs.rs.
    pub pending_apply: Option<Vec<usize>>,
}

pub rt_dose_selection: Option<RtDoseSelection>,
/// Decoded dose grids by SOP UID so re-selection never re-downloads.
pub dose_grid_cache: HashMap<String, DecodedDose>,
```

New method `MprViewer::set_dose_overlay(&mut self, overlay: OverlayLayer)`:
replaces the first `Colormap::Wash` overlay (or pushes if none), then
`refresh_isocenter_markers()`, `invalidate_dvh_cache()`, `invalidate_bev()`, and
`vp.invalidate()` for **all viewports**. (Note: the existing `push_overlay` path
does *not* invalidate viewports — it works today because the CT volume build
resets them afterwards. Replacement happens long after load, so the explicit
invalidation is required. The BEV dose signature re-hashes the overlay Arc each
frame, so BEV follows automatically.)

### 4. Initial selection — bundle View + tab wiring

**[rt_bundle_viewer.rs](../ui/rt_bundle_viewer.rs)** (line ~147): instead of
`doses.first()`, compute the initial set via the topology table above:

- classify PLAN doses with `classify_plan_doses`;
- `Single`/one PLAN → that dose; `DisjointTiles` → all PLAN doses;
  `Overlapping` → **empty set**; no PLAN at all → first dose.

`TreeAction::ViewRtDose` ([tree_view.rs:164](../ui/tree_view.rs)) changes: keep
the existing single-dose UID fields as the **anchor** (bundle lookup, dose-only
tab identity — use the first dose of the initial set, or the first bundle dose
when the set is empty) and add
`initial_dose_sop_uids: Vec<String>` (empty = ambiguous, open dialog, load no
dose).

**[tree_actions.rs](../app/tree_actions.rs)** `ViewRtDose` handler (both
branches, lines ~505 and ~592): replace the direct
`load_dose_overlay`/`load_dose_as_primary` spawn with the unified
`dose_worker::load_dose_selection` (section 6) for the resolved initial set;
when the set is empty, spawn nothing. `set_rt_bundle_display_info` (line ~1883)
— which already looks up the owning bundle — additionally stores on the viewer:

- `available = bundle.doses.clone()`, `topology = classify_plan_doses(..)`
- `shown/staged` flags from `initial_dose_sop_uids`
- `as_primary` per branch, `dialog_open = initial set empty`.

### 5. Info pane UI

**Dose meta pane** ([dose_wash.rs](../ui/mpr_viewer/info_pane/dose_wash.rs)):
prepend a "Displayed dose" section above the colour-stop grid when
`rt_dose_selection.available.len() > 1`:

- Current state line: single → its `selection_label()`; multiple →
  `Σ Sum of N doses` in an accent/warning colour, with hover text listing the
  summed labels; `DisjointTiles` auto-sum → `Σ Composite of N dose tiles`;
  nothing shown yet (ambiguous) → `— selection required`.
- Spinner + "Loading dose…" while `loading`.
- Button **"Select doses…"** → `dialog_open = true`, `staged = shown`.

Pane visibility ([info_pane/mod.rs:94](../ui/mpr_viewer/info_pane/mod.rs)):
extend `is_visible` for `DoseWash` to
`!overlays.is_empty() || rt_dose_selection.as_ref().is_some_and(|s| s.available.len() > 1)`
so dose-only tabs and the not-yet-decided ambiguous state can reach the
selector. Guard the colour-stop grid behind the existing "first visible
overlay" check.

**Selection dialog** (rendered from `MprViewer::show`, an `egui::Window`
(`.modal()` style, `id_salt("rt_dose_select_dialog")`), state-driven by
`dialog_open`):

- One checkbox per `available` entry (label = `selection_label()`), following
  the snapshot + deferred-changes pattern. Order: PLAN-family doses first, then
  BEAM by beam number (display order only — `available` indices stay
  authoritative).
- Context line depending on topology:
  - `Overlapping`, identical extents → "These PLAN doses cover the same region
    — they are likely alternative calculations. Select **one**, or sum
    explicitly."
  - `Overlapping`, partial → "These PLAN doses overlap; an automatic composite
    is not possible. Choose which to display."
  - `DisjointTiles` → "These PLAN doses tile disjoint regions; their sum is a
    lossless composite (pre-selected)."
- Rules hint: "One selection is shown directly; multiple selections are shown
  as a voxel-wise **sum**."
- Live warnings on the staged set (recomputed as checkboxes change):
  - staged mixes PLAN-family and BEAM →
    `⚠ Mixing PLAN and BEAM doses — the sum may double-count dose.`
  - ≥ 2 staged PLAN doses whose extents overlap (`extents_overlap`) →
    `⚠ Overlapping PLAN doses — the sum double-counts dose in the overlap region.`
  - staged doses with differing Frame of Reference UIDs → Apply **disabled**
    with `✗ Doses in different frames of reference cannot be summed.`
- **Apply** (enabled when ≥ 1 checked, differs from `shown`, `!loading`, and
  no FoR conflict): sets `pending_apply = Some(indices)`, `loading = true`,
  closes the dialog. **Cancel** just closes (in the ambiguous nothing-shown
  state the pane keeps showing `— selection required`).

**Sidebar** ([patient_info.rs](../ui/mpr_viewer/info_pane/patient_info.rs), the
`rt_bundle_info` grid, line ~115): add a `Dose` row showing the same current
state line (single label, `Σ Sum of N doses`, or `— selection required`) so the
shown dose is always visible without opening the pane — this is the "indicating
which one is shown" requirement.

### 6. Apply flow — action, worker, summation

**Drain** ([src/app/tabs.rs](../app/tabs.rs), next to the
`pending_open_instance` drain at line ~238): if
`viewer.rt_dose_selection.as_mut().and_then(|s| s.pending_apply.take())` yields
indices, push a new `TabAction::ApplyRtDoseSelection { tab_idx, indices }`;
handle it where the other `TabAction`s are handled. The handler:

- Resolves `indices` → `Vec<RtDoseInfo>` from the viewer's `available`.
- Splits into cached (`dose_grid_cache` hit → `DecodedDose` Arc clones) and
  missing (full UID tuples for backend retrieval).
- Spawns `dose_worker::load_dose_selection(backend, cached, missing, as_primary, tab_idx, tx, ctx)`.

**Worker** ([src/app/dose_worker.rs](../app/dose_worker.rs)):

- Refactor `decode_dose` to return `DecodedDose` (+ `dose_comment`); keep the
  existing entry points delegating to it (`load_dose_overlay` /
  `load_dose_as_primary` become thin wrappers or fold into the new fn).
- New `load_dose_selection` (also used for the **initial** load, section 4):
  decode missing doses, then combine:
  - **Single dose** → overlay from that grid (as today).
  - **Same grid** (origin, iop, spacing, dims equal within 1e-3) → direct
    voxel-wise add. This is the normal case for beam doses of one plan.
  - **Different grids** (tiled PLAN doses, beam doses on differing grids) →
    build a union grid: patient-space AABB of all inputs, per-axis spacing =
    min over inputs, axis-aligned orientation (doses are resampled the same
    way SEG masks are — increasing index = increasing patient coordinate);
    trilinear-sample each input (outside → 0 Gy) and add. Tiled doses fall out
    naturally: each contributes only inside its own extent. A small standalone
    trilinear sampler lives in the worker (the UI-side `dose_sample_trilinear`
    is `pub(super)` in
    [slice_extraction.rs](../ui/mpr_viewer/slice_extraction.rs); don't reach
    into UI from a worker). Non-axis-aligned input IOP: resample through the
    IOP like the SEG path; unit-test the axis-aligned cases.
  - **Union-grid size cap**: disjoint high-res tiles spread across a large
    extent can explode the union voxel count. Cap the summed grid at ~64 M
    voxels; when exceeded, coarsen the spacing uniformly to fit and `warn!`.
  - Recompute `max_gy` of the result → `default_dose_stops(max)`,
    `display_range = (0.1 * max, max)` (user's custom stops are intentionally
    reset — they were calibrated for a different max).
  - Overlay label: single → `selection_label()`; sum → `"Sum of N doses"`.
- Send `TaskResult::DoseSelectionReady { tab_idx, overlay: Box<OverlayLayer>,
  decoded: Vec<(String, DecodedDose)>, shown_indices: Vec<usize>, is_sum: bool,
  as_primary: bool }` (`decoded` = only the newly fetched grids, for the cache).
- **Primary mode** (`as_primary`): instead of an overlay, send the existing
  `SeriesViewerSpacing` / `SeriesViewerIop` / `SeriesViewerWl` /
  `MprVolumeReady` sequence (mirroring `load_dose_as_primary`) plus a
  lightweight result to update cache/selection state. Per the workspace
  invariant, do **not** send `SeriesViewerDone`.
- Errors → existing `TaskResult::SeriesViewerError { tab_idx }` and clear
  `loading` in the handler.

### 7. Task handler ([src/app/task_handler.rs](../app/task_handler.rs))

Handle `DoseSelectionReady` (next to `DoseOverlayReady`, line ~425):

- Insert `decoded` entries into `viewer.dose_grid_cache`.
- Overlay mode: `viewer.set_dose_overlay(*overlay)`.
- Update `rt_dose_selection`: `shown` from `shown_indices`, `loading = false`.
- Tab label: single dose → dose comment (as today, when non-empty); sum →
  `"Σ {bundle label}"` or `"Dose sum (N)"`.
- Status line: `"Dose selection applied"`.

## Edge cases

- **Doses with mismatched Frame of Reference**: cannot be summed. The topology
  classifier treats them as `Overlapping` (user decides), the dialog disables
  Apply for a mixed-FoR staged set, and the worker double-checks and refuses
  with a `SeriesViewerError` (defence in depth — the initial auto-path never
  produces such a set).
- **Extent unknown** (geometry tags missing at discovery): classify as
  `Overlapping` — conservative, the user decides; the dialog shows the dose
  with an `extent unknown` suffix.
- **Grid tags missing/degenerate at decode time** in one selected dose: skip it
  with a `warn!` and sum the rest; if all fail, error.
- **Selection while a previous apply is loading**: Apply is disabled
  (`loading`), so at most one worker per tab is in flight.
- **Tab closed mid-load**: `tab_idx` lookup in the handler already no-ops.
- **Memory**: cached grids are typically a few MB each (dose grids are coarse);
  the cache lives on the viewer and is dropped with the tab. The union-grid
  voxel cap (section 6) bounds the summed grid. No eviction needed.

## Out of scope

- True parallel multi-wash rendering (N independent overlays).
- Per-fraction (`FRACTION`, `CONTROL_POINT`, `BRACHY`) special semantics — they
  are listed and selectable like any other dose; `FRACTION`/`MULTI_PLAN` join
  `PLAN` in the topology classification.
- Weighted sums / dose scaling (e.g. fraction → total scaling).
- Oriented-bounding-box overlap test (AABB with tolerance is the first cut).
- Persisting the selection across sessions.

## Verification

`cargo build`, `cargo clippy --all-targets`, `cargo test` (new unit tests: beam
number extraction, extent computation, `selection_label`,
`classify_plan_doses` across the six topology cases, same-grid and union-grid
summation on synthetic 2×2×2 grids, tile summation preserving per-tile values).
The two `backend::filesystem` tests failing on Windows are pre-existing.

Manual GUI checklist (datasets: a plan with per-beam doses + a PLAN dose;
ideally also a study with tiled per-target PLAN doses and one with two
same-extent algorithm variants — use the find-test-data skill to locate
candidates in the filesystem index):

1. Open an RT bundle with ≥ 2 doses → sidebar shows a **Dose** row naming the
   initially shown dose; Dose pane shows the same and "Select doses…".
2. Open the dialog → every dose listed as
   `BEAM — Beam n — comment` / `PLAN — comment`; the current one is checked;
   PLAN doses listed before BEAM doses.
3. Select a single different dose → Apply → wash, DVH, isocenter Gy readouts
   and tab label all update; re-applying the previous dose is instant (cache).
4. Select all BEAM doses → Apply → wash shows the summed distribution;
   pane + sidebar show `Σ Sum of N doses`; DVH recomputes against the sum.
5. Check BEAM + PLAN together → mixing warning appears in the dialog; Apply
   still works and the sum is clearly badged.
6. **Tiled PLAN doses** (disjoint extents): View → the composite loads
   automatically, badged `Σ Composite of N dose tiles`; each tile's dose values
   are preserved at its own location (spot-check a voxel per tile against
   viewing that tile alone).
7. **Alternative PLAN doses** (overlapping/same extent): View → no dose is
   shown, the dialog opens automatically with the "alternative calculations"
   hint; selecting one shows it; selecting both shows the overlap
   double-counting warning before Apply.
8. Dose-only bundle (no CT): Dose pane still offers selection; applying swaps
   the primary volume without breaking W/L or cursor; ambiguous dose-only
   bundle shows the "Select the dose(s) to display" hint instead of a volume.
9. Bundle with exactly one dose → no selection UI anywhere (unchanged look).

## Open questions

1. Label wording: is `BEAM — Beam 3 — Field 3 LAO [EFFECTIVE]` acceptable, and
   should the beam **name** from the loaded RT Plan (`RtPlanBeam.name`) be
   appended when available (e.g. `Beam 3 "LAO 45"`)?
2. Should a BEAM+PLAN mixed sum and an overlapping-PLAN sum be merely warned
   about (planned) or hard-blocked?
3. Sum tab label: keep the bundle/plan label with a `Σ` prefix, or switch to
   `Dose sum (N)`?
4. Bundle with only BEAM doses (no PLAN dose): default to the first beam
   (planned, conservative) or auto-sum all beams — which is the plan dose the
   user probably wants?
5. Overlap tolerance: is "intersection deeper than half a voxel spacing on
   every axis" the right threshold, or should a small fractional-volume
   tolerance (e.g. < 1 % of the smaller grid) also count as disjoint?
