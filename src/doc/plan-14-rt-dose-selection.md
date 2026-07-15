# Plan 14 — RT Dose selection for multi-dose RT bundles

## Context

An RT bundle assembled by [rt_bundle_worker.rs](../app/rt_bundle_worker.rs) can
contain **several RTDOSE instances** (`RtBundle.doses: Vec<RtDoseInfo>`) — e.g. one
`PLAN` composite dose plus one `BEAM` dose per treatment beam, or several plan
doses. Today the **View** button in
[rt_bundle_viewer.rs](../ui/rt_bundle_viewer.rs) (line ~147) always loads
`bundle.doses.first()` and nothing in the MPR viewer tells the user which dose is
displayed or lets them switch.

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
is also the physically meaningful composite (beam doses sum to the plan dose),
and DVH/BEV/sampling stay correct with zero changes. True multi-wash compositing
(N independent overlays blended per pixel) is **out of scope** — it would touch
every consumer above and produce an unreadable wash anyway.

Consequences:

- 1 dose selected → that grid is the overlay, labelled with its own label.
- N > 1 selected → summed grid is the overlay, labelled `Sum of N doses` and
  badged in the UI (pane, sidebar, tab label).
- Any combination is allowed (BEAM+BEAM, PLAN+PLAN, BEAM+PLAN); a warning is
  shown when the staged selection mixes `PLAN` and `BEAM` doses, since that sum
  usually double-counts dose.

## Changes

### 1. Model — beam number + labels ([src/model/rt_bundle.rs](../model/rt_bundle.rs))

- Add to `RtDoseInfo`:
  ```rust
  /// Referenced Beam Number (300C,0006) from ReferencedRTPlanSequence →
  /// ReferencedFractionGroupSequence → ReferencedBeamSequence. Present for
  /// DoseSummationType == BEAM; None otherwise / when absent.
  pub referenced_beam_number: Option<i32>,
  ```
- Add `impl RtDoseInfo { pub fn selection_label(&self) -> String }`:
  `"{summation_type}"` (fallback `"DOSE"`), `+ " — Beam {n}"` when
  `referenced_beam_number` is set, `+ " — {dose_comment}"` when non-empty,
  `+ " [{dose_type}]"` when `dose_type` is non-empty and ≠ `PHYSICAL`.
  Example: `BEAM — Beam 3 — Field 3 LAO`.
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
  Re-export both from [src/model/mod.rs](../model/mod.rs).

### 2. Worker — extract the beam number ([src/app/rt_bundle_worker.rs](../app/rt_bundle_worker.rs))

- New tag consts: `TAG_REF_FRACTION_GROUP_SEQ = (300C,0022)`,
  `TAG_REF_BEAM_SEQ = (300C,0004)`, `TAG_REF_BEAM_NUMBER = (300C,0006)`.
- New helper `referenced_beam_number(obj) -> Option<i32>` walking
  `(300C,0002)` items → `(300C,0022)` items → `(300C,0004)` items →
  first `(300C,0006)`, lenient (missing levels → `None`, no panic).
  The existing stop tag `TAG_STOP_RTDOSE = (300C,0117)` already reads the whole
  `(300C,0002)` sequence, so **no extra network read** is needed.
- Populate the new field where `RtDoseInfo` is built (line ~455).
- Unit tests mirroring `plan_overview_yields_nested_rtstruct_uid`: nested
  sequence present → `Some(n)`; absent / partial nesting → `None`.

### 3. Viewer state ([src/ui/mpr_viewer/mod.rs](../ui/mpr_viewer/mod.rs), [types.rs](../ui/mpr_viewer/types.rs))

New state on `MprViewer` (initialised empty/None in `new()`, reset in the same
places `rt_bundle_info` is):

```rust
pub struct RtDoseSelection {
    /// All doses of the bundle, in worker order (stable; never reordered).
    pub available: Vec<RtDoseInfo>,
    /// Parallel to `available` — doses currently displayed.
    pub shown: Vec<bool>,
    /// Parallel to `available` — dialog checkbox staging.
    pub staged: Vec<bool>,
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

### 4. Wire the bundle's doses into the tab ([src/app/tree_actions.rs](../app/tree_actions.rs))

`set_rt_bundle_display_info` (line ~1883) already looks up the owning bundle for
the opened tab. Extend it (or add a sibling `set_rt_dose_selection`) to also
store on the viewer:

- `available = bundle.doses.clone()`
- `shown/staged = [d.sop_uid == opened_dose_sop_uid]`
- `as_primary = true` for the dose-only branch of `ViewRtDose`
  (line ~592), `false` for the overlay branch (line ~505).

Only done when `bundle.doses.len() >= 1`; the selection UI renders only when
`available.len() > 1`.

Optional nicety while here: in [rt_bundle_viewer.rs](../ui/rt_bundle_viewer.rs)
pick the **initial** dose as the first `PLAN` summation dose when present
(instead of `doses.first()`, which is arbitrary worker order), so the default
view is the composite dose.

### 5. Info pane UI

**Dose meta pane** ([dose_wash.rs](../ui/mpr_viewer/info_pane/dose_wash.rs)):
prepend a "Displayed dose" section above the colour-stop grid when
`rt_dose_selection.available.len() > 1`:

- Current state line: single → its `selection_label()`; multiple →
  `Σ Sum of N doses` in an accent/warning colour, with hover text listing the
  summed labels.
- Spinner + "Loading dose…" while `loading`.
- Button **"Select doses…"** → `dialog_open = true`, `staged = shown`.

Pane visibility ([info_pane/mod.rs:94](../ui/mpr_viewer/info_pane/mod.rs)):
extend `is_visible` for `DoseWash` to
`!overlays.is_empty() || rt_dose_selection.as_ref().is_some_and(|s| s.available.len() > 1)`
so dose-only tabs (primary-volume mode, no overlay) can reach the selector too.
Guard the colour-stop grid behind the existing "first visible overlay" check.

**Selection dialog** (rendered from `MprViewer::show`, an `egui::Window`
(`.modal()` style, `id_salt("rt_dose_select_dialog")`), state-driven by
`dialog_open`):

- One checkbox per `available` entry (label = `selection_label()`), following
  the snapshot + deferred-changes pattern.
- Rules hint: "One selection is shown directly; multiple selections are shown
  as a voxel-wise **sum**."
- Live warning when the staged set mixes `PLAN`-family and `BEAM` summation
  types: `⚠ Mixing PLAN and BEAM doses — the sum may double-count dose.`
- **Apply** (enabled when ≥ 1 checked, differs from `shown`, and `!loading`):
  sets `pending_apply = Some(indices)`, `loading = true`, closes the dialog.
  **Cancel** just closes.

**Sidebar** ([patient_info.rs](../ui/mpr_viewer/info_pane/patient_info.rs), the
`rt_bundle_info` grid, line ~115): add a `Dose` row showing the same current
state line (single label, or `Sum of N doses`) so the shown dose is always
visible without opening the pane — this is the "indicating which one is shown"
requirement.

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
  two existing entry points delegating to it.
- New `load_dose_selection`: decode missing doses, then combine:
  - **Single dose** → overlay from that grid (as today).
  - **Same grid** (origin, iop, spacing, dims equal within 1e-3) → direct
    voxel-wise add. This is the normal case for beam doses of one plan.
  - **Different grids** → build a union grid: patient-space AABB of all inputs,
    per-axis spacing = min over inputs, axis-aligned orientation (doses are
    resampled the same way SEG masks are — increasing index = increasing
    patient coordinate); trilinear-sample each input (outside → 0 Gy) and add.
    A small standalone trilinear sampler lives in the worker (the UI-side
    `dose_sample_trilinear` is `pub(super)` in
    [slice_extraction.rs](../ui/mpr_viewer/slice_extraction.rs); don't reach
    into UI from a worker). Non-axis-aligned input IOP: resample through the
    IOP like the SEG path; unit-test the axis-aligned cases.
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

- **Doses with mismatched Frame of Reference**: summing across FoRs is
  physically wrong; if `FrameOfReferenceUID` differs between selected doses,
  refuse in the worker with a `SeriesViewerError` (add the FoR UID to
  `RtDoseInfo` while extracting the beam number — tag (0020,0052), already
  inside the partial read).
- **Grid tags missing/degenerate** in one selected dose: skip it with a `warn!`
  and sum the rest; if all fail, error.
- **Selection while a previous apply is loading**: Apply is disabled
  (`loading`), so at most one worker per tab is in flight.
- **Tab closed mid-load**: `tab_idx` lookup in the handler already no-ops.
- **Memory**: cached grids are typically a few MB each (dose grids are coarse);
  the cache lives on the viewer and is dropped with the tab. No eviction
  needed.

## Out of scope

- True parallel multi-wash rendering (N independent overlays).
- Per-fraction (`FRACTION`, `CONTROL_POINT`, `BRACHY`) special semantics — they
  are listed and selectable like any other dose, labelled by summation type.
- Weighted sums / dose scaling (e.g. fraction → total scaling).
- Persisting the selection across sessions.

## Verification

`cargo build`, `cargo clippy --all-targets`, `cargo test` (new unit tests: beam
number extraction, `selection_label`, same-grid and union-grid summation on
synthetic 2×2×2 grids). The two `backend::filesystem` tests failing on Windows
are pre-existing.

Manual GUI checklist (dataset: a plan with per-beam doses + a PLAN dose — use
the find-test-data skill to locate one in the filesystem index):

1. Open an RT bundle with ≥ 2 doses → sidebar shows a **Dose** row naming the
   initially shown dose; Dose pane shows the same and "Select doses…".
2. Open the dialog → every dose listed as
   `BEAM — Beam n — comment` / `PLAN — comment`; the current one is checked.
3. Select a single different dose → Apply → wash, DVH, isocenter Gy readouts
   and tab label all update; re-applying the previous dose is instant (cache).
4. Select all BEAM doses → Apply → wash shows the summed distribution;
   pane + sidebar show `Σ Sum of N doses`; DVH recomputes against the sum.
5. Check BEAM + PLAN together → mixing warning appears in the dialog; Apply
   still works and the sum is clearly badged.
6. Dose-only bundle (no CT): Dose pane still offers selection; applying swaps
   the primary volume without breaking W/L or cursor.
7. Bundle with exactly one dose → no selection UI anywhere (unchanged look).

## Open questions

1. Label wording: is `BEAM — Beam 3 — Field 3 LAO [EFFECTIVE]` acceptable, and
   should the beam **name** from the loaded RT Plan (`RtPlanBeam.name`) be
   appended when available (e.g. `Beam 3 "LAO 45"`)?
2. Should a BEAM+PLAN mixed sum be merely warned about (planned) or hard-blocked?
3. Sum tab label: keep the bundle/plan label with a `Σ` prefix, or switch to
   `Dose sum (N)`?
