# Plan 72 — RT bundle tree

## Goal

The RT Bundles half of the Patient Overview shows each bundle as a card (▦) or
as a collapsing row with one line each for plan, structure set and dose (☰).
Both say *what the bundle is made of*, but not *what is in it*. This plan turns
the ☰ row into a tree that can be unfolded:

```
▾ ✓ Prostate                                         2024-01-15 14:30   [View]
  ▾ Dose  PLAN · PHYSICAL · "Final calc"            │ 120×98×75 · 2.5 mm · Gy
      Beam doses: 7 (BEAM, Beams 1–7)               (when the bundle has them)
  ▸ Plan  Prostate (PROST_70/28) · 28 fx · 7 Tx beams
      ▾ Dose References (2)
          1  TARGET  VOLUME  "PTV 70"   Rx 70.00 Gy  → ROI 3  PTV_70  [PTV]
          2  ORGAN_AT_RISK  VOLUME     max 75.00 Gy → ROI 9  Rectum  [ORGAN]
      ▾ Beams (7 + 1 setup)
          1  G181  CC  181° → 179°  Coll 30°  Couch 0°  178 CP  245.3 MU  6X
          …
          9  SETUP  kV-AP                                          (greyed)
  ▸ Structures  Pelvis ROIs · 14 ROIs
      ■ 3  PTV_70        PTV       ◂ Rx 70 Gy (DR 1)
      ■ 9  Rectum        ORGAN     ◂ DR 2
      ■ 1  BODY          EXTERNAL
      …
```

Order of the branches as requested: **Dose on top, then Plan, then
Structures.** That is also the DICOM reference direction (Dose → Plan →
Structure Set).

## Decisions (agreed with the user)

| Question | Decision |
|---|---|
| Where the details come from | The **existing background pass** (Phase 3, `preview_pass.rs`) fetches them, next to the card previews. The sweep keeps them too wherever it already reads the full object. There is no separate on-demand fetch. |
| When a branch can be unfolded | Only once its details are present. Until then, the branch header is shown greyed with a small spinner. |
| Persistence | Details are cached per SOP UID (a new `rt_detail` table), so they are there on the next open. |
| Placement | The tree is the body of the ☰ row. The ▦ cards stay as they are. |

## Evaluation

### How the data flows today

The bundles are built from very little: a header read, or a query answer
(plan-57). The full objects come later, and only in some cases:

| Backend | Sweep (Phases 1–2) | Background pass (Phase 3) |
|---|---|---|
| DICOMweb (transfer stops at the stop tag) | Header only. | Structure set + anchor dose per card, **for previews only**. |
| DIMSE / filesystem | The whole object is read and parsed during the sweep: RTPLAN through (300C,0061), RTSTRUCT through (3006,0080), RTDOSE through Pixel Data. | Runs only for objects resolved by query. |
| Any, plan-57 query path | Not retrieved at all. | Structure sets and doses as above; **plans never.** |
| Reopen with cache | Only new or changed objects are read. | Skips every object whose preview is cached. |

So "details become available with the previews" needs these changes:

1. **Keep what is parsed.** The sweep and the pass both hold full plans or
   structure sets in hand and throw everything away except the preview. They
   now also build a detail summary and cache it.
2. **ROI types.** RT ROI Observations (3006,0080) comes *after* the contours,
   and both struct stop tags end before it. `TAG_STOP_RTSTRUCT` moves from
   (3006,0080) to **(3006,0081)**. That adds a few hundred bytes, and both the
   sweep's C-MOVE read and the pass's read then contain the types.
3. **Plans join the pass.** A new `Job::Plan` for every plan whose detail is
   not cached: a full retrieve, no payload, at most a few MB of control points
   for VMAT. This covers plans resolved by the plan-57 query path and plans
   cached before this change. A plan the sweep *retrieves* needs no job: its
   read through (300C,0061) already contains the dose references and beams,
   on every backend, so the sweep keeps the detail itself (point 1).
4. **"Done" means preview *and* detail.** `jobs()` today skips a bundle as
   soon as one of its doses has a preview. It now also schedules a plan or
   structure set that lacks its detail, even when the card is fully drawn.
   Otherwise caches written before this change would never fill in.
5. **The pass always runs.** Today it is skipped on C-MOVE unless something
   was resolved by query. It now runs every time and returns immediately when
   `jobs()` is empty. That is what fills in details for an existing DIMSE
   cache, where the sweep reads nothing again.

The cost: every plan and structure set in scope is read once in full, not just
the ones the user unfolds. Plans are small. Structure sets are mostly fetched
already for the outline previews and overlays. After that, everything comes
from the cache. The pass already yields to viewer loads, one object at a time.

### What already exists and fits

- **The row is already a tree root.** `show_bundle_row`
  ([rt_bundle_viewer.rs](../ui/rt_bundle_viewer.rs)) is an egui
  `CollapsingState` with three flat lines in its body. The tree replaces that
  body. The header (title, date, View) stays as it is.
- **Dose details are already on hand.** `RtDoseInfo` has the summation type,
  dose type, comment, referenced beam, Frame of Reference and extent. The
  sweep's header read also passes Rows/Columns/Number of Frames/Pixel
  Spacing/Grid Frame Offset Vector but does not keep them. So the dose node
  needs **no extra fetch**: it is available as soon as the bundle is.
- **Parsers exist.**
  - `rtplan_worker::parse_dose_reference_overview` reads the Dose Reference
    Sequence (300A,0010): number, type, structure type, description,
    Referenced ROI Number, prescription/min/max/delivery max doses
    (`DoseReferenceEntry`, [rt_dose_ref.rs](../model/rt_dose_ref.rs)).
  - `rtplan_worker::parse_rtplan` reads (Ion) Beam Sequence into `RtPlanBeam`:
    number, name, type, delivery type, machine, meterset + unit, beam dose,
    fractions, and control points with angles and rotation direction.
  - `rtstruct_worker::parse_roi_name_map` / `parse_roi_type_map` /
    `parse_roi_color` read ROI names, RT ROI Interpreted Type (3006,00A4) and
    ROI Display Color.

  The tree reuses them, so its numbers cannot disagree with the viewers'.
  These parsers take `&DefaultDicomObject`. The sweep and the pass hand
  around `InMemDicomObject`, so the entry points used here are generalised to
  `&InMemDicomObject`. `DefaultDicomObject` derefs to it, so existing callers
  do not change.

## Design

### 1. Model — `src/model/rt_bundle_detail.rs` (new, pure, serde)

Display summaries, not the viewers' full types. They are serialised into the
cache, and the tree never needs control-point or contour data.

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RtObjectDetail { Plan(RtPlanDetail), Struct(RtStructDetail) }

pub struct RtPlanDetail {
    pub description: String,              // RT Plan Description (300A,0004)
    pub fraction_groups: Vec<FractionGroupSummary>,
    pub dose_refs: Vec<DoseRefSummary>,
    pub beams: Vec<BeamSummary>,          // Beam Sequence order
    pub is_ion: bool,
    /// Brachy, or a plan with no beam sequence at all: the tree says so
    /// instead of showing an empty "Beams (0)".
    pub has_beam_sequence: bool,
}

pub struct FractionGroupSummary { pub number: i32, pub fractions_planned: Option<i32>,
                                  pub beam_numbers: Vec<i32> }

pub struct DoseRefSummary {
    pub number: i32,
    pub description: String,
    pub ref_type: String,          // TARGET / ORGAN_AT_RISK
    pub structure_type: String,    // POINT / VOLUME / COORDINATES / SITE
    pub roi_number: Option<i32>,   // (3006,0084), into the plan's structure set
    pub prescription_gy: Option<f32>,
    pub min_gy: Option<f32>, pub max_gy: Option<f32>, pub delivery_max_gy: Option<f32>,
    pub point_mm: Option<[f32; 3]>,
}

pub struct BeamSummary {
    pub number: i32, pub name: String, pub description: String,
    pub delivery_type: String,     // TREATMENT / SETUP / …
    pub beam_type: String,         // STATIC / DYNAMIC
    pub radiation_type: String,    // PHOTON / ELECTRON / PROTON / … (300A,00C6)
    pub energy: Option<f32>,       // Nominal Beam Energy, CP 0 (300A,0114)
    pub machine: String,
    pub gantry_start_deg: Option<f32>, pub gantry_end_deg: Option<f32>,
    pub rotation: String,          // CW / CC / NONE, CP 0
    pub collimator_deg: Option<f32>, pub couch_deg: Option<f32>,
    pub control_points: usize,
    pub meterset: Option<f32>, pub meterset_unit: String,
    pub beam_dose_gy: Option<f32>,
}

pub struct RtStructDetail { pub rois: Vec<RoiSummary> }   // Structure Set ROI order

pub struct RoiSummary {
    pub number: i32, pub name: String,
    pub interpreted_type: String,  // (3006,00A4); empty when absent
    pub color: Option<[u8; 3]>,
    pub generation_algorithm: String, // (3006,0036)
}
```

Builders (in the workers, next to the parsers they wrap):
`rtplan_worker::plan_detail(&InMemDicomObject) -> RtPlanDetail` and
`rtstruct_worker::struct_detail(&InMemDicomObject) -> RtStructDetail`.

- Dose references go through `parse_dose_reference_overview` (the
  DoseReference viewer's parser, generalised to `&InMemDicomObject`) and
  `impl From<&DoseReferenceEntry> for DoseRefSummary`.
- Beams and fraction groups are read directly with the worker's own tag
  constants and helpers, **not** through `parse_rtplan`. As built: the tree
  wants every beam as written — `parse_beam` drops beams without control
  points (setup beams often have none) — and none of the MLC geometry, whose
  parsing and cross-check warnings would run for every plan in scope.
  `RtPlanBeam` is unchanged.
- ROIs reuse `parse_roi_type_map` / `parse_roi_color` (generalised to
  `&InMemDicomObject`), joined by ROI number.

A plan without dose references gives an empty list, not an error.

Pure helpers in the model file, all unit-tested:

- `roi_for(dose_ref, Option<&RtStructDetail>) -> RoiLink`, where
  `enum RoiLink { Resolved(&RoiSummary), NotInStructureSet(i32), StructureSetUnknown(i32), None }`.
  This is the dose-ref → ROI link. "Unknown" (no structure set, or its detail
  not in yet) is kept separate from "the structure set does not have this
  ROI", because only the second is a data problem.
- `refs_by_roi(plan_detail) -> HashMap<i32, Vec<&DoseRefSummary>>`, the
  reverse link that marks ROIs in the Structures branch.
- `beam_for_dose(dose, plan_detail) -> Option<&BeamSummary>`, which gives a
  BEAM dose its beam name.
- `roi_type_order(type) -> u8`: the display order of ROIs by type
  (EXTERNAL, PTV, CTV, GTV, …, ORGAN, AVOIDANCE, other, untyped), then ROI
  number. **Display-only**: `rois` keeps its file order.
- `plan_line(detail)`: `"28 fx · 7 Tx beams + 1 setup"`.

### 2. Dose node fields — extend `RtDoseInfo` (sweep)

Keep what the sweep already reads:

```rust
pub grid: Option<DoseGrid>,   // cols, rows, frames, pixel spacing (dy, dx), slice step
pub dose_units: String,       // (3004,0002) GY / RELATIVE — one new attribute
```

- `extract.rs`: `dose_info` fills them (it already reads the tags for
  `dose_extent_mm`). Add Dose Units (3004,0002) to `query_keys(RtKind::Dose)`
  so the plan-57 query path and the retrieve path stay identical. The
  perfect-SCP test catches it if they do not.
- Cache: new `rt_dose` columns via the existing `ALTER TABLE … ADD COLUMN`
  helper in `schema.rs`, and **`RT_SCAN_GEN` 6 → 7**
  ("RTDOSE rows carry their grid size and Dose Units").
- Max dose is **not** in scope. See Follow-ups.

### 3. Where details are collected

**`WorkingSet`** gains `details: HashMap<String, Arc<RtObjectDetail>>` (by SOP
UID), loaded from the cache next to `load_cached_previews`.

**Sweep (`retrieve`, Phases 1–2)**, when the full object is in hand:
- `RtKind::Plan`: always. `TAG_STOP_RTPLAN` (300C,0061) already passes dose
  references, fraction groups and beams, so the plan detail is built right
  there, on every backend, including DICOMweb.
- `RtKind::Struct`: when the read contained the contours (the same
  `has_contours` test that renders the outline preview). With the stop tag at
  (3006,0081), RT ROI Observations is in the read too.

**Background pass (`preview_pass.rs`, Phase 3):**
- `Job::Plan(RtPlanInfo)`, new: a plan without a detail (query-resolved, or
  cached from before this feature). Full read, no stop tag. Builds the detail
  only, renders nothing.
- `Job::Struct`: also builds and keeps the detail. Its stop tag is now
  (3006,0081).
- `jobs()` order: **plans, then structure sets, then doses**. Plans are the
  smallest and unlock the most of the tree. A structure set is queued if it
  lacks an outline/overlay (as today) **or** lacks a detail. A bundle whose
  card is already drawn can still queue its plan and structure set.
- `send` carries newly built details next to newly rendered previews.
- Fetch failures stay unremembered (as today): the next open tries again.
- The status line reads "Fetching previews and details… n / total".

**`run`**: the `if header_only || !by_query.resolved.is_empty()` guard around
`preview_pass::run` goes. The pass decides for itself, and an empty `jobs()`
returns before sending anything.

The module doc of `preview_pass.rs` and the Phase 3 comment in `mod.rs` are
updated: the pass now fills in previews *and* details.

### 4. App state and messages

- `RtBundleUpdate` gains `details: HashMap<String, Arc<RtObjectDetail>>`
  (the full map; Arc clones, a few KB per object). The preview-pass message
  gains `details: Vec<(String, Arc<RtObjectDetail>)>`, appended like
  `previews`.
- `RtBundleState` gains `details: HashMap<String, Arc<RtObjectDetail>>`,
  keyed by SOP UID, never by bundle index (rescans reorder bundles; two plans
  share one structure set). The handler applies it under the existing
  `TabId` + generation checks.
- Rescan forgets the scope's detail rows along with its previews.

### 5. Cache — table `rt_detail`

```sql
CREATE TABLE IF NOT EXISTS rt_detail (
    archive_key  TEXT NOT NULL,
    sop_uid      TEXT NOT NULL,
    kind         TEXT NOT NULL,          -- 'plan' / 'struct'
    detail_gen   INTEGER NOT NULL,
    built_at     INTEGER NOT NULL,
    last_used_at INTEGER NOT NULL,
    payload      TEXT NOT NULL,          -- serde_json of RtObjectDetail
    PRIMARY KEY (archive_key, sop_uid)
);
```

- Its own generation `RT_DETAIL_GEN = 1`, separate from `RT_SCAN_GEN` and
  `RT_PREVIEW_GEN`. Bumping it makes the background pass re-collect details
  without re-scanning metadata or re-rendering previews.
- JSON rather than typed columns: the shape is nested, only read whole, and
  never queried by field.
- `prune` caps rows LRU (`DEFAULT_MAX_DETAILS = 20_000`, a few KB each).
  `forget_studies` / `forget_archive` / `clear` cover the table.

### 6. UI — `show_bundle_row` becomes the tree

`rt_bundle_viewer.rs` stays where it is (panel and cards) and gains a child
module, `src/ui/rt_bundle_viewer/tree.rs`, for the row body — no `mod.rs`
needed. Pure
view: it reads `&RtBundleState` and pushes `TreeAction`s, as today. **No new
outputs**: nothing is requested from the UI.

**Node ids** are `id_salt((bundle.key(), "dose"|"plan"|"dref"|"beams"|"ss", sop_uid))`,
keyed by SOP UID, so open/closed state survives a rescan that reorders
bundles. The outer row's id also moves from its position to `bundle.key()`.

**Branch availability** (Plan and Structures; Dose is always available):

| Detail | Pass state | Header |
|---|---|---|
| present | — | collapsible, default closed |
| absent | sweep or pass still running | not collapsible, greyed, small spinner; hover: "Details are being fetched in the background" |
| absent | finished | not collapsible, greyed; hover: "Details could not be read — ↻ to retry" |

The header line itself (label, name, date, ROI/beam count from the sweep) is
always shown. Only the unfolding waits.

**Branches**

- **Dose** (default open). One node per dose. With more than one dose, they are
  grouped under `Doses (n)`, PLAN doses first, and:
  - the anchor/initially loaded dose (`initial_dose_selection`) is marked `●`;
  - the topology note from `classify_plan_doses`: "disjoint tiles, summed" /
    "overlapping, choose in viewer";
  - BEAM doses are named by their beam once the plan detail is in
    (`Beam 3 "G181"`), otherwise `Beam 3`.

  Line: summation · type · comment │ grid `cols×rows×frames` · spacing ·
  units. The hover shows FoR, extent and the SOP UID. ⋮/right-click:
  *Open attributes*, *View* (this dose as the initial selection, through the
  existing `ViewRtDose` with `initial_dose_sop_uids = [this]`).
- **Plan**. Header: label (name) · date, plus `· 28 fx · 7 Tx beams (+1
  setup)` once the detail is in. Children:
  - **Dose References (n)**: number, type, structure type, description,
    prescription (or max for an OAR), → ROI link (`roi_for`):
    - Resolved: ROI number, colour swatch, name, `[type]`. Clicking it
      opens the Structures branch and scrolls to that ROI, highlighting it
      briefly.
    - StructureSetUnknown: `ROI 3`, with a small spinner while the structure
      set's detail is still expected.
    - NotInStructureSet: `⚠ ROI 3 not in structure set`.
    - COORDINATES/POINT references show their point in mm instead.
    - A plan without any: "No dose references" (not hidden, so absent and
      missing cannot be confused).
  - **Beams (n)**: one line per beam in Beam Sequence order; setup beams
    greyed and counted separately. Static: `G 180°`. Arc:
    `G 181° → 179° CC`. Collimator, couch, CP count, meterset + unit,
    radiation type/energy (`6X`, `PROTON 150 MeV`). The hover shows the
    machine, beam type and description. A plan without a beam sequence
    (brachy) says so.

  Plan ⋮: *View plan* (`ViewRtPlan`), *Open attributes*. (*Dose
  references…* was dropped: `TreeAction::ViewDoseReferences` addresses the
  plan by its position in the browser tree, which the overview does not have.
  See Follow-ups.)
- **Structures**. Header: label · n ROIs · date. Children: one line per ROI,
  ordered by `roi_type_order` (display-only), each with swatch, number, name,
  type and the `◂ Rx 70 Gy (DR 1)` marker from `refs_by_roi`. With more than
  about 30 ROIs, they are grouped into sub-branches by type (`Targets`,
  `Organs`, `Other`). ⋮: *Open attributes*, *View structure set*.

**Missing components** keep today's messages ("Retrieving structure set…",
"(referenced structure set not available)", "No RT Dose") as leaf lines in the
corresponding branch position.

**Filter:** unchanged. Matching ROI and beam names would make the filter depend
on how far the background pass has got. Possible later, once details are
reliably complete (Follow-ups).

**Grid (▦) card:** unchanged.

## Steps

1. **Model:** `rt_bundle_detail.rs` with types, mappings and pure helpers +
   tests. `RtPlanBeam` gains `radiation_type` / `nominal_energy`. Generalise
   the plan/ROI parser entry points to `&InMemDicomObject`. Add
   `plan_detail` / `struct_detail` builders.
2. **Dose fields:** `DoseGrid` + `dose_units` on `RtDoseInfo`, `dose_info`,
   `query_keys`, cache columns, `RT_SCAN_GEN` 7.
3. **Cache:** `rt_detail` table, `details`/`put_details`, prune/forget wiring,
   `RT_DETAIL_GEN`.
4. **Collection:** `WorkingSet::details` (+ cache load), harvesting in
   `retrieve`, `TAG_STOP_RTSTRUCT` → (3006,0081), `Job::Plan`, new `jobs()`
   rules and order, the pass always runs, messages and `RtBundleState::details`.
5. **UI:** `rt_bundle_viewer/tree.rs`, branch availability. Update `doc/main_window.md` (RT Bundles section).

Steps 1–4 can be tested without the GUI. Step 5 is the GUI change.

## Tests

- Model: `roi_for` (all four `RoiLink` outcomes), `refs_by_roi` with two refs
  on one ROI, `beam_for_dose`, `roi_type_order` keeps file order within a
  type, `plan_line` with/without fraction groups and setup beams, the
  `From` mappings (arc vs static, ion beam, missing CP 0).
- Builders: a synthetic RTPLAN → `RtPlanDetail`; the same plan read only up to
  `TAG_STOP_RTPLAN` gives the **same** detail (the sweep relies on that); a
  synthetic RTSTRUCT read up to the new `TAG_STOP_RTSTRUCT` still has its
  interpreted types; a plan with no Dose Reference Sequence → empty
  `dose_refs`; a brachy-like plan → `has_beam_sequence == false`.
- `preview_pass::jobs` (existing test module): a fully drawn bundle whose plan
  and structure set lack details queues both; plans come first; nothing is
  queued twice; a bundle with everything cached queues nothing.
- Cache: detail round-trip, generation mismatch ignored, forget/prune.
- Extract: `dose_info` grid/units from a header and from a query answer (the
  perfect-SCP test covers the new key).

## Manual test checklist (user)

1. DICOMweb, fresh cache: open a patient's RT Bundles → ☰. Dose branches are
   open at once with grid size and units. Plan/Structures headers are greyed
   with spinners, and become unfoldable one by one while "Fetching previews
   and details…" counts up. Plans unlock first.
2. Unfold Plan: dose references + beams, and the fraction count on the Plan
   line. Unfold Structures: ROIs with type and colour, sorted by type, with
   Rx markers on targets.
3. Close and reopen the tab: everything is unfoldable immediately, with no
   background pass banner.
4. DIMSE: a fresh open has plans unfoldable right after the sweep; structure
   sets too. An open over a cache from before this change fills the details
   in through the background pass.
5. Click a dose reference's ROI: the Structures branch opens and scrolls to it.
6. Bundle with per-beam doses: the doses are named by beam once the plan detail
   is in, and the anchor is marked.
7. Plan whose referenced structure set is missing: dose references show
   `ROI n` without a warning. Structure set present but lacking the ROI: ⚠.
8. VMAT plan: arc beams show start → stop and direction. Setup beams greyed.
   Ion plan and (if available) a brachy plan render without errors.
9. Open a viewer while the pass runs: the pass pauses (as today) and continues
   afterwards.
10. Pull the network mid-pass, then reopen: the greyed branches say "could not
    be read". ↻ fetches them.
11. Rescan: open branches stay open and refill.
12. Grid view unchanged. Timeline marker selection still outlines the row.
13. Filesystem connection.

## Follow-ups (not in scope)

- *Dose references…* in the Plan menu: needs a UID-addressed way to open the
  DoseReference viewer tab.
- The plan's fraction count in the grid card's hover.
- Max dose on the dose node, from the pass's `max_frame` for doses it renders.
- Filter over ROI and beam names once details are in.
- RT Images (DRRs) per beam under the beam node, from `located_plan_images`.
- Per-node actions into the viewer (open a beam in BEV, solo an ROI).
- Rename `preview_pass` to something like `fill_pass`, since it now does more
  than previews.
