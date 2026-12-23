# Plan 90 — Structure-based phantom kind

Status: **S1–S5 implemented** (S5: 2026-12-23), see §12. S4 and S5 await
the manual check (§9 items 1–5, 9–10). **S6–S7 planned next** (§13): a skull
from the procedural head bent onto the patient's organs. A new phantom kind next to the
cranial and geometric ones (plan 61). Its anatomy comes from an existing RT
Structure Set instead of a procedure: the External is the body, the targets
and organs are inserts.

See also: plan 58 (SDF tree, Lipschitz bookkeeping, export profiles), plan 60
(targets, `StructureInfo::target`, codes), plan 61 (kinds, `RoiRule::Own`,
fixed HU, `GridLayout`), plan 75 (RTSTRUCT parsing for conversion, even-odd
rule, segment codes), plan 48 (`CLOSEDPLANAR_XOR`).

---

## 1. Goal and non-goals

### 1.1 Goal

From an RTSTRUCT in the browser tree, *Create phantom from structure set…*
opens a phantom tab whose phantom:

- has the **External** as its body: skin, a fat layer and soft tissue inside;
- has every **closed-contour ROI** as an insert that paints a material
  (tissue, fixed HU) or none (ROI only, the default for CTV and PTV);
- is in the **source's patient coordinates**, so a PTV is where it was;
- exports like any phantom: CT, SEG, RTSTRUCT, RT Plan and RT Dose (plan 61
  §7.5), with new UIDs, a new Frame of Reference and the phantom's own
  patient identity.

The use is test data with realistic target and OAR shapes and arrangements:
DVH and plan checks on a known CT, contour round trips, dose-engine smoke
tests on a CT whose every voxel value is known.

### 1.2 Non-goals

- **The patient's own anatomy where no ROI describes it.** The skull and
  the other filler tissue come from the procedural head bent onto the
  patient's organs (§13.3): plausible, not the patient's. Only the ROIs are
  the patient's, and their positions are exact.
- Interpolating shapes between contour planes. The phantom is the stack of
  slabs the contours describe (§3.2). Treatment planning systems differ
  here too; slabs are the definition the source contours support exactly.
- **Point ROIs** (isocentre, markers): ignored, not listed, no warning.
- Open contours, and contour sets whose planes are not parallel (§3.1):
  reported and skipped.
- Bone, air cavities or lungs that no ROI describes, **outside the head**.
  Below the procedural head (neck, trunk) the External holds only the
  structure set's ROIs.
- A face that looks right. The face is cut off by default (§13.2); the
  test data is about where the lesions lie relative to the organs at risk.

---

## 2. Source and recipe

### 2.1 Entry

- Tree context-menu action on an RTSTRUCT instance (`tree_actions.rs`), any
  backend. A worker fetches the instance through `Arc<dyn DicomBackend>`,
  parses it in **patient mm** with `dicomhelper::rt::structure_set::
  parse_rtstruct` (never from a loaded MPR tab, which is in MPR-local mm, as
  plan 75 §1 says) and sends the result (`TaskResult`, keyed by the new
  phantom tab's `TabId`).
- `KindTag::Structures` ("Structure set") is listed in the kind selector, but
  `new_recipe` returns `None` for it: such a recipe needs a source. The
  selector shows a hint that points to the tree action.

### 2.2 Recipe

```rust
pub struct StructurePhantom {
    pub version: u32,                 // STRUCTURES_VERSION
    pub source: SourceRef,
    pub body: BodyLayers,
    pub rois: Vec<RoiSetting>,        // source ROI order; precedence see §4
    pub background_hu: f32,          // −1000
}

pub struct SourceRef {
    pub sop_instance_uid: String,
    pub contour_hash: u64,            // over the normalised contours (§2.4)
    pub label: String,                // Structure Set Label, for the form
}

pub struct BodyLayers {
    pub skin_mm: f32,                 // 2.0;  0 = none
    pub fat_mm: f32,                  // 6.0;  0 = none
    pub core: Material,               // Tissue(SoftTissue)
}

pub struct RoiSetting {
    pub roi_number: i32,              // the source's ROI Number: the key
    pub name: String,                 // copied, editable
    pub interpreted_type: String,     // copied; written on export
    pub include: bool,
    pub material: Material,
    pub precedence: i32,              // higher wins where ROIs overlap
    pub dose_gy: f32,                 // 0 = none (plan 61 §7.5)
    pub color: [u8; 3],               // copied (ROI Display Color) or drawn
}

pub enum Material { RoiOnly, Tissue(Tissue), FixedHu(f32) }
```

- Externally tagged in `PhantomKind` like the others:
  `"kind": {"Structures": {…}}`. Old recipes are unaffected.
- **The contours are not in the recipe.** It references the source by SOP
  Instance UID and is re-resolved when built, through the local index
  (`ReferenceQueryable`) or the backend of the tab that opened it. A
  missing source, or one whose `contour_hash` differs, loads the recipe
  with an error in the form ("source structure set not available" /
  "changed since this recipe was made") and builds nothing. See §11 for
  embedding.
- The **fingerprint** (deterministic UIDs, preview identity) covers the
  recipe including `contour_hash`, so the same source and settings give the
  same UIDs.

### 2.3 Patient data

The phantom is derived from patient data, unlike the procedural kinds.
What shapes go in (a face included) is the user's choice; the feature
makes sure no other patient data does.

- Nothing from the source's patient, study or series modules is copied
  (names, IDs, dates, descriptions, institution, operators). The export
  writes the phantom export settings' identity, as for every kind.
- Copied: ROI names, interpreted types, colours and geometry. Nothing else.
- The tab shows a fixed notice: "Derived from a patient's structure set.
  Not anonymous data."
- The recipe file contains the source's SOP Instance UID. The save dialog
  says so.
- Logs (plan 86): counts, ROI counts and plane counts only. No UIDs, no ROI
  names (they can contain free text).
- Tests use only synthetic structure sets built in code (§8).

### 2.4 Normalised contours

What the build consumes, and what `contour_hash` hashes: per included ROI,
its closed contours (`CLOSED_PLANAR` and `CLOSEDPLANAR_XOR` alike), points
rounded to 0.001 mm, in source order. Closed contours on one plane of one
ROI always combine by **even-odd (XOR)**, whatever their declared type, as
plan 75 §2.2 does: any consumer must assume XOR.

---

## 3. Contours → shapes (phantom crate)

The crate gets plain data, no dicom-rs:

```rust
pub struct ContourStackInput {
    pub normal: DVec3,                // unit; shared by every contour
    pub planes: Vec<f64>,             // global plane positions along normal, sorted
    pub rois: Vec<RoiContours>,
}
pub struct RoiContours {
    pub loops_per_plane: Vec<(usize, Vec<Loop>)>,  // plane index → loops in plane coordinates
}
```

### 3.1 Planes (app side)

- Each contour's plane normal comes from its points (Newell's method). All
  contours of all included ROIs must agree within 1e-3 rad. Otherwise the
  build fails with the first offending ROI named. An oblique or sagittal
  contour set is fine as long as it is consistent: the shape is built in the
  plane frame and placed with one `Sdf::Transform`.
- A contour whose points leave its own plane by more than 0.05 mm is
  dropped with a warning.
- **Global planes:** the positions `n · p` of all contours, clustered at a
  0.05 mm tolerance. When the referenced image series is reachable (plan 75
  `grid.rs`), its slice positions are added, so a plane where an ROI has no
  contour is still a plane, not a reason to stretch the neighbouring slabs.

### 3.2 Slabs

- Plane `k` owns the slab between the midpoints to its neighbours. The
  first and last planes extend by half the spacing to their only
  neighbour. This handles a non-uniform spacing.
- An ROI occupies the slabs of the planes where it has contours. A plane in
  between without a contour of that ROI stays a **gap**, as it is in the
  source (a skipped slice is the source's statement, not ours to fill).

### 3.3 `Sdf::ContourStack`

A new SDF variant, Lipschitz 1, exact where it matters:

- **Sign:** even-odd parity of the point's own slab's loops
  (`contour::inside`). On a plane this agrees with the source contours by
  construction, and with plan 75's raster.
- **Outside:** the exact distance to the union of the ROI's slab prisms,
  i.e. the minimum over its slabs of the extruded-prism distance
  `q = (d₂, |z − z_c| − h/2)`, `f = min(max(qx, qy), 0) + |max(q, 0)|`,
  where `d₂` is the signed 2D distance to the slab's loops. Slabs further
  away in `z` than the best value found so far are skipped.
- **Inside:** the exact distance to the complement, up to a cap `C`: the
  minimum over slabs `j` within `C` in `z` of `√(dz_j² + d₂,j²)` (point's
  column inside `j`'s region) or `dz_j` (outside it), and the stack's end
  faces. `f = −min(D, C)`. Clamping keeps `|f|` a lower bound and the
  Lipschitz constant 1, so culling stays safe. `C` is at least the deepest
  inset used (§4.2) plus 4 mm, default 32 mm.
- **2D distance index** per slab: a uniform grid of edge buckets (about 4 mm
  cells) with a ring search for `d₂`, and per-row crossing lists for the
  parity. An External of 400 points per plane is then about a dozen edges
  per lookup.
- `bbox`: the union of the slab boxes. `Sdf::accelerate` builds bound
  grids as for any expensive part (plan 58 §5.2).

Tests (§8) compare against a brute-force evaluation, check sampled
`|∇f| ≤ 1`, and check agreement with the even-odd rule.

---

## 4. Tree, materials, ROIs

### 4.1 Tree

```
root
 ├─ ROI with the highest precedence
 ├─ …
 ├─ ROI with the lowest precedence
 └─ external        (ContourStack, roi_rule Own, EXTERNAL)
     ├─ skin         (Inset 0 … skin_mm)
     ├─ fat          (Inset skin_mm … skin_mm + fat_mm)
     └─ core         (the rest)
```

- As in the geometric kind (plan 61 §5.3), the ROIs are top-level siblings
  before the body, every one `RoiRule::Own`. Each ROI therefore keeps its
  whole shape, and the label volume is "highest precedence wins". The
  `StructureInfo` order (structure index identity) is the source ROI order
  with the External first, fixed at build. Precedence changes only the tree
  order, through the tree builder's explicit id order.
- An ROI that reaches more than 1 mm outside the External gets a warning.
  It paints on air there, as a geometric insert does.
- **ROI-only nodes** (`Material::RoiOnly`): a new `Node::paints(false)`.
  The label evaluation skips such a node, and `roi_masks` evaluates it as
  an `Own` ROI. One `StructureInfo` per node, as before. The label volume
  never holds its id.
- Skin and fat are modelling layers (`roi: false`), as in the head.

### 4.2 Default materials

The first match wins; every one can be changed in the form (§6).

1. **By name**, case-insensitive, with TG-263 laterality suffixes (`_L`,
   `_R`) stripped. A small table in `model/phantom.rs`:

   | Names | Material |
   |---|---|
   | Brain | `GrayMatter` |
   | Brainstem, SpinalCord | `WhiteMatter` |
   | Eye, Globe | `Vitreous` |
   | Lens | `Lens` |
   | Parotid, Submandibular | `FattyGland` |
   | Thyroid | `Thyroid` |
   | Bone_*, Mandible, Femur_Head, Spine, Vertebra* | `CancellousBone` |
   | Lung, Lungs | fixed −850 HU |
   | Trachea, Airway | fixed −1000 HU |
   | Heart, A_*, V_* (vessels) | `Blood` |
   | Bladder | fixed 5 HU |
   | Muscle* | `Muscle` |

2. **By RT ROI Interpreted Type:**

   | Type | Material |
   |---|---|
   | GTV | `Tumor` |
   | CTV, PTV, TREATED_VOLUME, IRRAD_VOLUME, CONTROL, DOSE_REGION | ROI only |
   | CAVITY | fixed −1000 HU |
   | BOLUS | fixed 0 HU |
   | SUPPORT, FIXATION | fixed −400 HU |
   | MARKER, REGISTRATION, ISOCENTER | ROI only |
   | ORGAN, AVOIDANCE, other, empty | `SoftTissue` |

- Default precedence: GTV > CTV > PTV > other ROI-only > materials
  ordered by **ascending volume** (a structure inside a larger one wins,
  e.g. Lens over Eye, Brainstem over Brain) > External.
- Default dose: 0 except PTVs, which get 1 Gy (an RT Dose export then has
  a target), as for the lesions.

### 4.3 Interpreted type

`model::phantom::interpreted_type` derives the type from key, target and
dose today. `StructureInfo` gets `interpreted_type: Option<String>`. When
set it wins, so the export writes the source's type (`PTV` stays `PTV`,
`AVOIDANCE` stays `AVOIDANCE`). `StructureInfo::target` is set for GTV, CTV
and PTV.

---

## 5. Grid and export

### 5.1 Grid

- `GridLayout::Anchored`, over the External's box plus the ROIs' boxes and
  a margin, with the usual presets (1 mm, 2 mm, custom).
- **Match source CT** (S9): when the referenced series is reachable, the
  internal grid and the exported CT take its geometry (orientation,
  spacing, rows and columns, slice positions). Contour planes then lie on
  CT slices, and the RTSTRUCT export's BRTO profile references the image on
  each contour's plane.

### 5.2 Export

- CT, SEG, RTSTRUCT, RT Plan and RT Dose as for the other kinds. ROIs are
  traced from their `Own` masks (`Phantom::roi_contours`), so an exported
  ROI is the source ROI as sampled on the phantom grid.
- Codes: `rtstruct_to_seg::codes::codes_for` (user mapping file, the TG-263
  table, the interpreted type, then the generic fallback). The SEG and the
  RTSTRUCT observations both use it. It moves to a shared module if the
  phantom export cannot reach it as it is.
- **Source contours, verbatim** (S9, an export option): the RTSTRUCT
  carries the source contours unchanged instead of the traced ones. Only
  with *Match source CT* (§5.1), so every contour lies on a CT slice. This
  is the exact test fixture: same contours, new CT, known voxel values.

---

## 6. Form

```
Structure set: "<Structure Set Label>"         [Rebuild from source]
  ⚠ Derived from a patient's structure set. Not anonymous data.
  Body   Skin [2.0] mm   Fat [6.0] mm   Core [Soft tissue ▾]
  ─────────────────────────────────────────────────────────────────────
   ✓  Name        Type      Material            Prec.  Dose (Gy)
  [✓] External    EXTERNAL  (body)                —      —
  [✓] PTV1        PTV       ROI only        ▾   [▲▼]   [1.00]
  [✓] GTV1        GTV       Tumour          ▾   [▲▼]   [0.00]
  [✓] Brainstem   ORGAN     White matter    ▾   [▲▼]   [0.00]
  [ ] Couch       SUPPORT   −400 HU         ▾   [▲▼]   [0.00]
  ─────────────────────────────────────────────────────────────────────
  Warnings: "Ring_PTV: open contours only, skipped" …
```

- The material combo offers *ROI only*, every `Tissue`, and *Fixed HU…*.
- The External's row cannot be unticked. Without an External (no ROI of type
  `EXTERNAL`; else the first one named `External`/`Body`, case-insensitive)
  the build fails with that message.
- Edits use the deferred-change pattern (CLAUDE.md). The preview rebuilds as
  for the other kinds.

---

## 7. Steps

| Step | Content | Done when |
|---|---|---|
| S1 | Crate: `ContourStackInput`, slabs (§3.2), `Sdf::ContourStack` with 2D distance index (§3.3) | Distance, Lipschitz and even-odd tests (§8) green |
| S2 | Crate: `structures::build(&…) -> Phantom` with the tree of §4.1, `Node::paints`, body layers; `STRUCTURES_VERSION` | Label and ROI-mask tests green; render cost measured (§8) |
| S3 | App: `PhantomKind::Structures`, recipe, fingerprint, source resolution and hash, plane detection (§3.1), default materials (§4.2), `StructureInfo::interpreted_type` | Recipe round trip; synthetic RTSTRUCT → phantom test |
| S4 | Tree action, worker, form (§6), notice, warnings | Manual checklist (§9) items 1–5 |
| S5 | Body layers from the outer surface only (§13.1); defacing cut plane, on by default (§13.2) | Cavity and defacing tests (§13.6); manual items 9–10 |
| S6 | Crate: `Warp` (affine + thin-plate spline, gridded), `Sdf::Warp`, fold check; the model interior in `structures::build` (§13.3–13.4) | Warp and self-fit tests (§13.6) |
| S7 | App: pairing by name, recipe fields, form (pair column, interior choice), progress stage (§13.5) | Recipe round trip; manual items 11–13 |
| S8 | Export: interpreted types, codes through `codes_for` | Round-trip tests (§8) |
| S9 | *Match source CT* grid, verbatim source contours | Manual items 6–7; verbatim round-trip test |
| S10 | User documentation in `doc/`, plan-61 cross-reference | — |

S5–S7 come before the export steps: the bone matters for the test data
S8 and S9 export.

---

## 8. Tests

All on structure sets built in code: no clinical file, no fixture path.

- **ContourStack:**
  - distance against brute force (all edges, all slabs) at random points,
    inside and outside, at most 1e-4 mm apart below the cap;
  - sampled `|∇f| ≤ 1 + ε`; box lower bound;
  - sign equals even-odd for: square, donut (XOR hole), two islands,
    island in a hole, two overlapping `CLOSED_PLANAR` contours on one
    plane (XOR, not union);
  - non-uniform plane spacing: slab bounds at the midpoints; a gap plane
    stays empty;
  - an oblique (rotated) contour set equals the axial one rotated.
- **Build:**
  - a box External with a sphere PTV and a smaller GTV inside: labels are
    GTV in the GTV, core in the rest of the PTV (ROI only), fat and skin at
    the External's surface with the set thicknesses (in-plane, ±1 voxel);
  - precedence: swapping two overlapping ROIs swaps the label in the
    overlap, and both ROI masks stay whole;
  - an ROI-only node never appears in the label volume;
  - nothing outside the External but an ROI sticking out, plus a warning.
- **App:** a synthetic RTSTRUCT → recipe → phantom; mixed plane normals
  fail; a changed contour changes `contour_hash` and refuses to build;
  defaults of §4.2 by name and by type.
- **Export round trip:** exported RTSTRUCT ROIs re-parsed and rasterised
  (plan 75 `raster.rs`) on the phantom grid equal the source ROIs
  rasterised on the same grid (Dice ≥ 0.99; exactly equal on the source
  planes with *Match source CT*); interpreted types and codes as in the
  source; verbatim contours byte-equal in their point data.
- **Cost:** a synthetic External of 150 planes × 400 points plus 20 ROIs:
  the build in under 2 s, the 2 mm preview render in no more than twice the
  cranial seed-0 2 mm render (plan 58 §13.14 method). If slower, coarsen the
  bucket grid or cache `d₂` per slab row.

---

## 9. Manual check

1. On an RTSTRUCT with an External, a GTV, a PTV and a few OARs: *Create
   phantom from structure set…*. A phantom tab opens with the notice, the
   ROI table and the defaults of §4.2.
2. Preview: the body has a skin line and a fat layer. The GTV is brighter
   than soft tissue, the PTV is visible only as an ROI, OARs have their
   materials.
3. Overlay the source RTSTRUCT on the source CT and the phantom's on the
   phantom: same positions (cursor readout in patient mm).
4. Move Brainstem below Brain in precedence: the brainstem disappears from
   the CT and stays whole as an ROI.
5. Untick an ROI: it is gone from the CT and from the ROI list.
6. With *Match source CT*: the exported CT has the source CT's geometry,
   and the exported RTSTRUCT's contours lie on its slices.
7. Export with verbatim contours, reopen: the contours coincide with the
   source's.
8. Save the recipe, load it: same phantom. Delete the source from the
   index, load again: the "not available" error, no crash.
9. A head set whose External has air-cavity holes (nose, mouth): the holes
   are air lined by soft tissue, no fat band around them; the outer surface
   still has skin and fat.
10. Preview with defacing on (the default): no body in front of the plane;
    the lens, globe and every included ROI are whole. Untick *Remove the
    face*: the face is back.
11. A head set with Brain, Brainstem, eyes and optic nerves, *Interior:
    procedural head*: a skull around the patient's Brain ROI, the
    patient's Brainstem and eyes where their contours are, no bone in the
    skin or fat layer, no bone in front of the cut.
12. The pair column shows the model organ each ROI pairs with. Clear the
    Brainstem's pair: the fit changes slightly, and the model's brainstem
    is gone from the CT (only the patient's remains).
13. Cursor on a lesion and on the Brainstem in source and phantom: the
    same patient-mm positions (the interior never moves an ROI).

---

## 10. Decisions

- **Slabs, no interpolation** between contour planes (§1.2, §3.2).
- **Even-odd for every closed contour,** whatever the declared type
  (§2.4).
- **Recipe references, does not embed** the contours (§2.2).
- **No demographics carried over** (§2.3).
- ~~No defacing.~~ Replaced (2026-12-22): **defacing on by default**
  (§13.2). The face is irrelevant to this test data and the cut removes
  most of the patient's likeness. The user can switch it off.
- **Point ROIs are dropped** (§1.2).
- **Interior from the procedural head, bent onto the patient (§13.3),**
  not a skull shell inset from the External. A layer that follows the skin
  puts bone into the nose, lips, ears and neck.
- **The model moves, the patient never does.** The CT stays in the
  source's patient coordinates; every ROI is placed verbatim. The warp only
  says where the model's tissue goes.
- **What cannot be paired is dropped** (§13.4): a model organ with no
  patient counterpart is not painted; its parent tissue fills its place.

---

## 11. Later

1. **Embedding the contours** in the recipe: self-contained and
   reproducible elsewhere, at the cost of a file that carries the
   patient's shapes. An explicit "embed source contours" option with its
   own warning. Not in v1.
2. **Shape-based interpolation** between planes, as an option, for
   phantoms with coarse contour spacing. Maybe.
3. ~~Procedural interior~~: now S6–S7 (§13.3).
4. **Model bone as ROIs** (Skull, vertebrae) in the export, for tests that
   need a bone contour. Not in v1: the ROI list is the patient's.
5. **A model below the head** (neck to pelvis), so the interior covers
   more than the head.

---

## 12. Implementation notes

- **S1:** `crates/phantom/src/contour_stack.rs`: `PlaneFrame` (`project`,
  `to_world`; axial normal gives `u = x`, `v = y`), `slab_bounds`,
  `ContourStackInput` / `RoiContours` → `shapes(cap)`, `ContourStack`;
  `Sdf::ContourStack(Arc<…>)` and `Sdf::contour_stack` in `sdf.rs`.
  - The 2D index is one grid of `h ≈ √(box area / edges)` mm (0.5–16 mm)
    per region: per cell, the edges meeting it (nearest-edge ring search);
    per row, the edges whose `y` range meets it (parity).
  - Slabs are half-open `[lo, hi)` along the normal.
  - Every pruning test is widened by a little (`beyond`, `widen`), so it
    can let a candidate through that cannot win but never drops one that
    might. That keeps `eval_clamped(p, c) == eval(p).max(−c)` bit for bit,
    which the tree relies on, whatever the float rounding.
  - The `Debug` form is a content hash plus slab counts: it is the bound
    grid cache key (`GridCache`), and the data would make it huge.
  - `cost()` is `ACCELERATE_COST`, so a stack in a union gets a bound grid.
  - The finite-difference gradient test (`lipschitz_bounds_hold`) reads up
    to ≈ 1.02 on contour stacks: near a crease (a minimum over slabs and
    edges), central differences along different axes come from different
    branches. As with the frusta, contour stacks are checked on pairs of
    points instead (`contour_stacks_are_lipschitz_one`, at 0.02 and 3 mm).
- **S2:** `crates/phantom/src/structures.rs`: `StructuresSpec` (the
  contours, the External's index, `BodyLayers`, one `RoiSpec` per ROI) →
  `build` → `Phantom`, or a `BuildError` (no External, an External without
  contours, a count mismatch). `Material` and `BodyLayers` are serde types
  in the crate, for the app's recipe to hold. `STRUCTURES_VERSION = 1`.
  - Keys: `external` (`geometric::BODY_KEY`, so `interpreted_type` already
    says EXTERNAL), `body_fat`, `body_core`, and `roi_<source index>`. The
    External node is the outermost layer: skin, or fat or the core when the
    layers before it are 0 mm.
  - **ROI-only nodes:** `Node::paints(false)`, recorded as
    `StructureInfo::paints` (serde default `true`). The tree keeps them in
    a list of their own (`StructureTree::roi_only`) that no label descent
    visits, so `Ball` indices into the painting roots stay valid;
    `own_shape`, `bounds` and `renumbered` see both.
  - `Node::treatment_target` marks a target without claiming a TG-263 name
    (`Node::target` does both).
  - The External's cap is `max(32, skin + fat + CULLING_DEPTH_MM)`: exact
    as deep as the tree's clamp asks, no deeper.
  - "Reaches outside" is measured at the ROI's contour points against the
    External's SDF, cheaply, and on the source planes only.
  - Cost (release, `structures_cost`, ignored test): External of 150 planes
    × 400 points plus 20 ROIs of 64 points: build 0.62 s; 2 mm render
    0.44 s for 0.95 M voxels, against 0.74 s for 1.68 M voxels for cranial
    seed 0, i.e. about 1.07 × per voxel.
- **S3:** `src/model/phantom_structures.rs` (no dicom-rs): the source as a
  parser hands it over (`SourceStructureSet`), `ResolvedStructureSet::
  resolve` (§2.4, §3.1), the recipe part `StructurePhantom` with
  `SourceRef` / `RoiSetting`, and the default tables (§4.2).
  `PhantomKind::Structures`, `KindTag::Structures` ("Structure set",
  `new_recipe` → `None`) in `model/phantom.rs`.
  `dicomhelper::rt::structure_set::phantom_source` reads an RTSTRUCT into
  the source (all contours, referenced or not).
  - **The resolved source rides along, unsaved:** `StructurePhantom::
    resolved` is `#[serde(skip)]`; `attach` checks the SOP Instance UID and
    the contour hash. Equality compares the saved fields and the attached
    source's hash. The fingerprints hash the saved fields, which hold
    `contour_hash`, so attaching changes neither.
  - **A fallible build:** `PhantomRecipe::try_build() -> Result<Phantom,
    String>` (the preview worker reports a `SeriesViewerError`, the export
    an `ExportEvent::Failed`); `build()` is test-only. `PhantomRecipe::
    bounds()` gives a structure-based phantom's extent without building it
    (`structures::bounds`, `ContourStackInput::roi_box`, the same box bit
    for bit), so the form's export-grid summary on the UI thread stays
    cheap.
  - **Departure from §3.1, the parallel test:** 10⁻³ rad on each
    contour's own normal rejected a whole set over one sloppy contour (a
    point 0.5 mm off tilts it by 6·10⁻³). Now a contour is flat when its
    points lie within 0.05 mm along the *common* normal (that of the
    largest contour). A contour that is not flat is dropped with a warning
    when it is tilted by at most 0.02 rad (≈ 1°), and fails the build,
    naming its ROI, when it is tilted further (another orientation).
  - Near-zero components of the common normal are snapped to 0, so an
    axial set gets the exact axial frame and its planes are the images'
    planes to the last bit.
  - **Departure from §4.3:** `StructureInfo::target` is *not* set for
    GTV/CTV/PTV. `target_dose_gy` gives every target 1 Gy by default
    (plan 60's lesions), which would prescribe to every GTV and CTV. The
    dose comes from `RoiSetting::dose_gy` alone (PTVs 1 Gy by default), and
    the type from `StructureInfo::interpreted_type` (new, serde-optional),
    which `interpreted_type()` now prefers over its derivation.
  - The hash covers ROI numbers and the closed contours' points rounded to
    0.001 mm, not names (those are settings in the recipe).
  - Logs: the preview worker logs a structure-based phantom's warnings as
    a count only; they name ROIs (§2.3).
  - The default precedence uses an ROI volume estimated per plane (nested
    loops alternate sign) times the slab thickness.
  - Test `a_phantom_structure_set_rebuilds_its_masks`: the cranial
    phantom's own 4 mm RTSTRUCT, read back, gives every ROI's mask again
    voxel for voxel on the same grid (30-odd ROIs).
  - `phantom_source` carries `expect(dead_code)` outside tests until the
    S4 tree action calls it.
- **S4:** `app/phantom_source.rs`: the tree action *Create Phantom from
  Structure Set…* (instance context menu of an RTSTRUCT) opens or focuses
  the phantom form and reads the instance on a worker
  (`DicomBackend::get_object`, `phantom_source`, `resolve`);
  `TaskResult::PhantomSourceReady { tab_id, purpose, result }` goes to
  the form by `TabId`. `SourcePurpose::NewRecipe` makes a recipe with the
  defaults (the current one goes to the kind stash); `Attach` gives a
  loaded recipe (or a stashed one) its source.
  - **Re-resolving a loaded recipe:** loading one asks the app for its
    source (`PhantomRequest::FindSource` → `TabAction::PhantomFindSource`).
    The worker finds it through the active connection's local index
    (`ReferenceQueryable::study_series_for_sop`) only; without an index or
    a hit, the form shows "not available" with a *Find source* button
    (e.g. after switching connections). Preview is disabled until a source
    is attached. Looking it up on a remote archive by SOP UID is not done.
  - **Form** (`ui/phantom_tab/structures.rs`): notice, source label,
    body layers (skin, fat, core, outside HU), and the ROI table. Rows are
    listed by precedence, highest first (display order only; rows are
    addressed by their index in `rois`); ⏶/⏷ swap two neighbours'
    precedence values. The External's row is first, always ticked, its
    material "(body)". The material combo shows each tissue with its mean
    HU from the recipe's tissue table. *Rebuild from source* (§6) became
    *Reset to defaults*: `from_source` on the attached source.
  - The kind selector enables *Structure set* only when the form holds
    such a recipe (shown or stashed); otherwise it points to the tree
    action.
  - Warnings: the resolve warnings (dropped contours) in the form; the
    build warnings (ROI without contours, ROI outside the External) as the
    preview tab's warning banner. Logs keep counts only.
  - The save dialog's title says the file holds the source's SOP
    Instance UID and ROI names (§2.3).
  - **Deferred to S9:** the referenced image series' slice positions as
    planes (§3.1). Without them, the planes are those of the contours, so
    a slice on which no ROI has a contour still stretches its neighbours'
    slabs.
  - `Tissue::label()` in the crate, for the combo.
  - **Generation progress** (after the first manual test: on a clinical
    set the preview took long with "No frames loaded yet…" on screen).
    The preview tab now shows the stage, *Step 1 of 2: building the
    shapes* with a bar (`structures::build_reporting` →
    `StructureTree::build_reporting`, per ROI checked and per shape
    built), then *Step 2 of 2: rendering the CT* with the renderer's bar
    (`TaskResult::MprBuildStage`, `MprViewer::set_build_stage`). The log
    gives each phase's time (shapes, CT, ROI masks). The check against the
    External now evaluates an ROI's points in parallel.
  - Tests: `ui::phantom_tab::tests`: a read set becomes the shown recipe
    (stash, kind switching, export patient following); a loaded recipe
    gets its source attached and equals the one made; a changed source
    and a failed read are reported.
- **S5:** `RoiContours::filled` (`contour_stack.rs`), `Deface` /
  `DefacePlane` and the changed `body_node` (`structures.rs`).
  `STRUCTURES_VERSION = 2`: an External with holes builds differently, also
  from an old recipe.
  - **Layers:** with holes or a face cut, `body_fat` (or `body_core`) is no
    longer an inset of the External node but has its own shape, the filled,
    uncut External offset inwards. The External node clips it. Without
    either, the tree is the old, cheaper inset chain.
  - "Bare core" holds for a cavity wall deeper than skin + fat below the
    outer surface. Nearer to it, the outer surface's own layers reach the
    wall. A cavity that is open to the outside within a plane (a nostril's
    slice) is outer surface there, not a hole.
  - **Keyhole contours:** a hole reached through a channel of no width in
    one single loop is a hole too. A loop is cut where it passes a point
    twice (1 µm grid) before the nesting test. A channel with a real
    width is not recognised.
  - **Departure from §13.2, the cut:** not a subtraction at the root but an
    intersection of the External node with the half-space. Every ROI lies
    behind the plane by construction, so nothing else needs cutting, and the
    model interior (S6) will be clipped as the External's child. The
    External's ROI is cut with it. The phantom's bounds end at the cut.
  - The cut is placed by the ROIs' boxes, kept in `ResolvedRoi::bounds`, so
    the form shows the deciding ROI and the depth removed without touching
    the contours. For an oblique set the box is a little larger than the ROI:
    the cut then lies slightly further forward, never through an ROI.
  - The form warns when the cut removes nothing.
  - Cost: `structures_cost` now also measures an External with a cavity on
    every plane, without and with the cut. Build / 2 mm render: plain 1.3 /
    1.6 s, cavity 2.9 / 2.3 s, cavity and cut 2.9 / 2.3 s; cranial seed 0
    renders in 2.1 s. The machine was about 2.8 × slower than for S2's
    figures (cranial 0.74 s then), so compare within this row only: the
    second surface doubles the build, and the render stays within §8's
    2 × cranial.

---

## 13. Defacing, cavities and the model interior (S5–S7)

Prompted by the first clinical preview (2026-12-22): the phantom had no
bone at all (the source has no bone ROI), and each air cavity of the
External was lined with the 6 mm fat layer. What the test data must keep
is the position of lesions relative to each other and to the organs at
risk (brainstem, eyes, optic pathway). The face does not matter.

### 13.1 Body layers from the outer surface only (S5)

Today skin and fat are insets of the External's SDF, which measures from
every surface, the walls of its holes included. A hole (nasal or oral
cavity, a loop nested inside another) therefore gets skin and fat too.

- The crate builds a second stack, the **filled External**: per plane only
  the loops at nesting depth 0 (in no other loop), holes filled.
- Skin and fat are insets of the filled External, intersected with the
  External itself. A hole stays air (outside the External) and meets the
  core directly.
- An island inside a hole (depth 2) is part of the External but not of the
  filled stack's surface: it has no skin or fat, only core.

### 13.2 Defacing (S5)

A cut plane, on by default for this kind.

- **Plane:** normal along the patient's anterior axis (−y in DICOM LPS,
  whatever the patient position, since contours are in patient
  coordinates). Position: the most anterior point of any **included** ROI
  other than the External, minus a margin (default 5 mm). Every included
  ROI therefore stays whole by construction. The cut never depends on
  names or landmarks.
- **Effect:** everything anterior to the plane is background, the
  External and the model interior included. The exported External is
  traced from the mask, so it is cut the same way.
- **When it cuts little:** if an included ROI reaches the face (a lesion in
  the nose, a bolus), the plane moves forward with it. The form says so,
  naming the ROI that decides the plane (in the form only, not in logs).
- **Recipe:** `deface: Deface { enabled: bool, margin_mm: f32 }`. New
  recipes get `enabled: true`; a recipe without the field loads with
  `enabled: false`, so its saved output does not change. The fingerprint
  covers it.
- In the crate: a half-space subtracted at the root (`Sdf::Plane`, already
  exact), above every ROI node, after the ROIs' "outside the External"
  check.
- Not the anonymizer's defacing (plan 57): nothing is written into
  existing images, and there is no dental block. The phantom never had the
  patient's teeth.

### 13.3 The model interior (S6, S7)

The cranial phantom (plan 58) supplies what the structure set lacks,
chiefly the skull. It is **bent onto the patient**; the patient is never
moved.

1. **Model.** `Anatomy` at a fixed seed, **without its lesions** (no
   metastases, no oedema). Its organs carry TG-263 names (Brain,
   Brainstem, Eye_L/R, Lens_L/R, OpticNrv_L/R, OpticChiasm, Pituitary,
   Cochlea_L/R, SpinalCord, Parotid_L/R, …): the pairing keys.
2. **Pairs.** Each included patient ROI is paired with at most one model
   organ by name (§13.5). The patient's External pairs with the model's
   external, over the cranium only (above the model's skull base): the
   patient's neck and shoulders do not match a model neck. Lesions,
   targets and other unpaired ROIs are not landmarks.
3. **Corresponding points,** found the same way on both sides, as both are
   SDFs:
   - per paired organ: the centroid and the six extremes along its
     principal axes (from a 2 mm mask over its box), so elongated organs
     (optic nerves) fit along their length;
   - Brain and External: rays from the brain's centroid (64 directions,
     upper hemisphere and lateral), the surface found by bisection along
     each ray. This places the skull between brain and scalp.
4. **Warp** `W: patient → model`, fitted directly in that direction (no
   inversion): least-squares affine (the head's size and pose; patient and
   model share the LPS axes, so this starts from the centroid shift), then
   a thin-plate spline on the residuals with a small regularisation, so
   near-conflicting landmarks give a smooth compromise, not a fold. A few
   hundred points: one dense solve.
5. **Gridded:** a TPS evaluation is a sum over every landmark, far too
   slow per SDF sample. `W` is sampled once on a 4 mm grid over the
   patient's head box and interpolated trilinearly. Each cell yields its
   Jacobian.
6. **Fold check:** a cell with `det J ≤ 0.2` (folding or crushing) makes
   the build fall back to the affine part only, with a warning in the
   preview banner.
7. **`Sdf::Warp { inner, warp, lipschitz }`:** `f(p) = inner(W(p)) / L`,
   with `L` the largest singular value over all cells times 1.05. Then
   `|f(p) − f(p')| ≤ |p − p'|`, so `f` stays a valid distance bound and
   culling and bound grids stay safe. Outside the grid, `W` is the affine
   part.

### 13.4 Composition: who paints where

```
root
 ├─ deface cut                (background anterior to the plane)
 ├─ patient ROIs              (by precedence, verbatim, as now)
 └─ external                  (patient's, as now)
     ├─ skin, fat             (insets of the filled External, §13.1)
     └─ core
         ├─ model interior    (Warp of the model, below its own fat layer)
         └─ core material     (where the model has nothing: neck, beyond its extent)
```

- **The patient's skin and fat win** over the model. A model skull that
  comes too close to the surface is cut there, so bone never shows in the
  skin or fat layer.
- **The model's own skin, fat and outside** are not used. Those regions
  take the patient's core material.
- **Paired organs: exactly one of the two paints.** If the patient's ROI
  paints a material, the model's organ is dropped. If the patient's ROI is
  *ROI only*, the model's organ paints, warped into place. The default for
  a paired **Brain** is *ROI only*, so the model's grey and white matter,
  ventricles and CSF show inside the patient's brain outline. Other paired
  organs keep the defaults of §4.2.
- **Unpaired model organs are dropped:** every node with a TG-263 name
  that no patient ROI pairs with. Its parent's tissue fills its place: an
  unpaired cochlea becomes petrous bone, an unpaired parotid becomes neck
  soft tissue. A dropped node takes its subtree with it.
- **Kept without pairing:** the skeleton (skull with diploë and sinuses,
  mandible, teeth, vertebrae, hyoid) and the unnamed filler tissue (CSF,
  falx, grey and white matter, muscle). This is what the interior is for.
  Exception: model air spaces outside the skull (pharynx, larynx and
  trachea air) are dropped, since air at a guessed position would mislead
  a dose calculation.
- **No model node is an ROI** of the phantom. The ROI list, the exported
  RTSTRUCT and the SEG are the patient's ROIs only (§11.4 for bone ROIs).

### 13.5 App and form (S7)

- **Pairing by name:** ROI names normalised (case, spaces, `_`, `-`
  removed) and matched against the model's TG-263 names, with a few
  synonyms (Globe → Eye, OpticNerve → OpticNrv, Chiasm → OpticChiasm,
  BrainStem → Brainstem, Cord → SpinalCord). Laterality must agree.
- **Recipe:** `interior: Interior`, either `CoreMaterial` (today's
  behaviour, the serde default for old recipes) or `ProceduralHead { seed,
  pairs: Vec<(roi_number, model_key)> }`. New recipes get
  `ProceduralHead` when the Brain pairs, otherwise `CoreMaterial`.
- **Form:** in the Body section, *Interior* [Soft tissue | Procedural
  head] and *Remove the face* [✓] with its margin. The ROI table gets a
  *Model* column: the paired model organ, a combo to change or clear it.
  A note under the table lists the model organs that will be dropped,
  grouped by region.
- The interior needs a paired Brain (the rays start from it). Without one,
  *Procedural head* is disabled with that reason.
- **Progress:** *Step 1 of 2* includes the fit (pairing points, solve,
  grid) as part of its bar.
- **Logs:** the number of pairs, the landmark count, the RMS fit residual
  in mm, whether the fold check fell back. No ROI names.

### 13.6 Tests (all synthetic)

- **Cavities:** a box External with a hole: the hole's wall is core, not
  fat; the outer surface keeps skin and fat at their thicknesses.
- **Defacing:** the plane lies at the foremost included ROI minus the
  margin; no included ROI loses a voxel; nothing anterior to the plane but
  background; an unticked ROI does not move the plane.
- **Warp:**
  - identical landmarks give the identity (within 1e-4 mm);
  - a known affine is recovered;
  - crossing landmarks trip the fold check, and the fallback is affine;
  - `|f(p) − f(p')| ≤ |p − p'|` on sampled pairs for `Sdf::Warp`.
- **Self-fit:** the cranial phantom at seed A, exported to a structure
  set in code (as `a_phantom_structure_set_rebuilds_its_masks` does),
  is the patient; the model is seed B. The result has:
  - a skull (cortical bone) around the patient's Brain;
  - the warped model organs' centroids within 2 mm of the patient's;
  - no bone in the skin or fat layer, none anterior to the cut;
  - with Cochlea removed from the patient set, no cochlea label (bone
    there instead).
- **Recipe:** `deface` and `interior` round-trip; an old recipe without
  them loads with defacing off and `CoreMaterial`, and builds the same
  phantom as before.
