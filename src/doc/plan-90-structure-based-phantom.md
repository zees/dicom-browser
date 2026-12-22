# Plan 90 — Structure-based phantom kind

Status: **proposal** (2026-12-22). A new phantom kind next to the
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

- **Procedural anatomy inside the External** (fitting the cranial head into
  it). Possibly later, as its own plan, on top of this kind.
- Interpolating shapes between contour planes. The phantom is the stack of
  slabs the contours describe (§3.2). Treatment planning systems differ
  here too; slabs are the definition the source contours support exactly.
- Point ROIs, open contours, and contour sets whose planes are not parallel
  (§3.1): reported and skipped.
- Bone, air cavities or lungs that no ROI describes. Inside the External
  there is only what the structure set has.
- De-identification of the *shape*: defacing the External. See §2.3 and §11.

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

The phantom is derived from patient data, unlike the procedural kinds. A
head External is a face surface, and the ROI layout identifies too.

- Nothing from the source's patient, study or series modules is copied
  (names, IDs, dates, descriptions, institution, operators). The export
  writes the phantom export settings' identity, as for every kind.
- Copied: ROI names, interpreted types, colours and geometry. Nothing else.
- The tab shows a fixed notice: "Derived from a patient's structure set:
  the shapes may identify the patient. Not anonymous data."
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
- **Match source CT** (S6): when the referenced series is reachable, the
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
- **Source contours, verbatim** (S6, an export option): the RTSTRUCT
  carries the source contours unchanged instead of the traced ones. Only
  with *Match source CT* (§5.1), so every contour lies on a CT slice. This
  is the exact test fixture: same contours, new CT, known voxel values.

---

## 6. Form

```
Structure set: "<Structure Set Label>"         [Rebuild from source]
  ⚠ Derived from a patient's structure set: the shapes may identify the
    patient. Not anonymous data.
  Body   Skin [2.0] mm   Fat [6.0] mm   Core [Soft tissue ▾]
  ─────────────────────────────────────────────────────────────────────
   ✓  Name        Type      Material            Prec.  Dose (Gy)
  [✓] External    EXTERNAL  (body)                —      —
  [✓] PTV1        PTV       ROI only        ▾   [▲▼]   [1.00]
  [✓] GTV1        GTV       Tumour          ▾   [▲▼]   [0.00]
  [✓] Brainstem   ORGAN     White matter    ▾   [▲▼]   [0.00]
  [ ] Couch       SUPPORT   −400 HU         ▾   [▲▼]   [0.00]
  ─────────────────────────────────────────────────────────────────────
  Warnings: "Marker_1: no closed contours, skipped" …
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
| S5 | Export: interpreted types, codes through `codes_for` | Round-trip tests (§8) |
| S6 | *Match source CT* grid, verbatim source contours | Manual items 6–7; verbatim round-trip test |
| S7 | User documentation in `doc/`, plan-61 cross-reference | — |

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

---

## 10. Decisions

- **Slabs, no interpolation** between contour planes (§1.2, §3.2).
- **Even-odd for every closed contour,** whatever the declared type
  (§2.4).
- **Recipe references, does not embed** the contours (§2.2). Revisit in
  §11.
- **No demographics carried over** (§2.3).

---

## 11. Open points

1. **Embedding the contours** in the recipe would make it self-contained
   and reproducible elsewhere, at the cost of a file that carries the
   patient's shapes. An explicit "embed source contours" option with its
   own warning is possible; not in v1.
2. **Defacing**: cropping the External in front of the face (an option on
   head sets). It would make the result less identifying but changes the
   test data. Needs a decision on what "face" means geometrically.
3. **Shape-based interpolation** between planes, as an option, for
   phantoms with coarse contour spacing.
4. **Procedural interior** (the cranial head fitted into the External):
   the non-goal of §1.2, as its own plan.
5. **Point ROIs** (isocentre, markers) could become RT Plan isocentres or
   fiducial markers in the CT. Not in v1.
