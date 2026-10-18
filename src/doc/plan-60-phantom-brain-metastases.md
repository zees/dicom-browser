# Plan 60 — Brain metastases in the procedural phantom

Status: **M1–M5 implemented**; the M4 manual check (§9) is pending. See
§11 for where the code departs from the text. Extends `plan-58-procedural-phantom.md`, which listed
lesions as a non-goal of v1 with "each its own plan" (§1.2, §10 "Later").

See also: plan 58 §4.1 (SDF tree, Lipschitz bookkeeping), §4.2 (subtree
ROIs), §4.4 (`PhantomParams`, recipes), §13.15 (export codes); plan 59
(the brain's `Field` nodes).

---

## 1. Goal and non-goals

### 1.1 Goal

The user can put brain metastases into a phantom, in one of two ways:

1. **Random:** a number of lesions, scattered plausibly over the brain,
   with diameters drawn between a minimum and a maximum (defaults 3 mm and
   40 mm).
2. **Defined:** a list of lesions, each with a position and a diameter.

Each lesion is its own ROI (`GTV1`, `GTV2`, …, TG-263 target naming, §5.2)
in the label volume, the SEG and the RT Structure Set, typed as a GTV. The use is test data for RT tools:
stereotactic radiosurgery planning, multi-lesion DVHs, contour import and
export, lesion counting.

### 1.2 Non-goals

- **Contrast enhancement.** The phantom renders non-contrast CT, where
  metastases are roughly isodense with grey matter. Ring enhancement belongs
  to the contrast-phase plan that plan 58 §10 lists for later. This plan
  keeps the per-lesion structure (rim, necrotic core) that such a plan will
  need.
- Other lesion types (primary tumours, infarcts, haemorrhage as its own
  entity), mass effect (midline shift, compressed ventricles), lesions
  outside the brain (skull, dura, leptomeninges).
- Picking positions with the mouse in the viewer. Coordinates are typed in.
  This could be added later on top of the defined list.

---

## 2. What a metastasis looks like here

Per lesion, from the inside out:

| Part | Tissue | HU (non-contrast) | When |
|---|---|---|---|
| Necrotic core | `Necrosis` (new) | ≈ 15 | diameter ≥ 20 mm; core ≈ 0.5 × diameter |
| Tumour | `Tumor` (new) | ≈ 40 (isodense to grey matter) | always |
| or haemorrhagic tumour | `Hemorrhage` (new) | ≈ 65 | about 1 lesion in 10, drawn |
| Vasogenic oedema | `Edema` (new) | ≈ 18 (below white matter) | in white matter only |

- **Shape:** a sphere with a gentle noise displacement (about 8 % of the
  radius), so lesions are round but not perfect. The displacement goes
  through the existing `Sdf::displace` and its Lipschitz bookkeeping.
- **Oedema** follows the white matter and spares the cortex. That is what
  makes it look right on CT: hypodense "fingers" into the gyri. It comes
  for free from the tree. The oedema node is a child of `white_matter` and
  `cerebellar_wm`, so it is clipped to them (§4.2).
  - Its extent is a sphere of radius `r + e`. The margin `e` is drawn per
    lesion, 0 to 1.5 × r and at most 30 mm: small lesions can have large
    oedema. An `edema_scale` parameter scales `e`; 0 switches oedema off.
- New tissues are appended to `Tissue` (plan 58 §13.15: saved HU tables are
  positional and load leniently).

---

## 3. Parameters

New field `PhantomParams::metastases: Metastases`. It is serde-defaulted,
so old recipes load unchanged with no lesions, and `ANATOMY_VERSION` stays
the same: without lesions nothing renders differently.

```rust
pub struct Metastases {
    pub mode: MetastasisMode,         // None (default) | Random | Defined
    pub random: RandomMetastases,     // kept when the mode changes
    pub defined: Vec<Metastasis>,     // kept when the mode changes
    pub edema_scale: f32,             // 1.0; 0 = no oedema
}

pub struct RandomMetastases {
    pub count: u32,                   // 5
    pub min_diameter_mm: f32,         // 3.0
    pub max_diameter_mm: f32,         // 40.0
    pub seed: u64,                    // own seed: rerolling keeps the anatomy
}

pub struct Metastasis {
    pub center_mm: [f32; 3],          // DICOM patient coordinates (LPS)
    pub diameter_mm: f32,
    pub hemorrhagic: bool,            // false
    pub edema_mm: Option<f32>,        // None = drawn as in random mode
}
```

- Both settings are kept, so switching modes loses nothing.
- **Coordinates** are the exported CT's patient coordinates. The phantom
  frame (LPS mm, origin at the AC–PC midpoint) is written unchanged as
  Image Position Patient: the export test checks that the volume origin
  equals the grid origin. What the user reads off an exported CT can
  therefore be typed straight back in. Step M4 checks that the viewer's
  cursor readout shows the same numbers.
- **Limits** (enforced in the form and clamped on load):
  `1 ≤ min ≤ max ≤ 60` mm; `count ≤ 100`; defined diameters 1–80 mm.

---

## 4. Random placement

A deterministic draw from `RandomMetastases::seed` (mixed with nothing from
the anatomy draw), lesion by lesion.

1. **Diameter:** log-uniform between min and max, so small lesions are
   more common than large ones, as clinically. With the defaults the median
   is about 11 mm.
2. **Region:** 80 % cerebrum, 15 % cerebellum, 5 % brainstem, the usual
   clinical split (roughly by blood flow). The diameter is capped per
   region: brainstem 15 mm, cerebellum 30 mm.
3. **Position:** rejection sampling in the region's bounding box. A
   candidate centre `c` with radius `r` is accepted when:
   - the whole lesion is inside the brain hull: `brain(c) ≤ −0.8 · r`. Up
     to a fifth of the radius may reach the surface, where cortical lesions
     sit;
   - it is in the drawn region (posterior fossa, brainstem, or neither);
   - it keeps 2 mm from the ventricles, the hippocampi and the deep grey
     nuclei;
   - it keeps 2 mm from every lesion already placed.
   - **Grey–white junction preference:** a candidate whose centre lies
     between the cortex and 15 mm below the hull is always kept. A deeper
     one is kept with probability 0.3.
4. **Running out of room:** after 2000 rejected candidates for one lesion,
   it is drawn again with a diameter 20 % smaller, down to the minimum. A
   lesion that still does not fit is skipped. The anatomy reports
   "placed 8 of 10" (`Anatomy::warnings`), and the form shows it.
5. **Stability:** each lesion uses its own sub-stream
   (`seed ⊕ index`). Raising the count from 5 to 6 keeps the first five
   lesions where they were. Changing min or max moves them all, which is
   expected.

The placement tests need the brain's shapes (hull, ventricles, posterior
fossa, brainstem, deep nuclei). `brain.rs` and `fossa.rs` build them as
`Sdf` values anyway. They are passed to the placement before the nodes are
made, with no second evaluation of the tree.

**Defined lesions** are taken as given. A lesion that reaches outside the
brain is clipped to it, as every child of `brain` is. Such a lesion, or one
overlapping another, gets a warning ("GTV3 reaches outside the brain").
It is not moved.

---

## 5. Tree, ROIs and export

### 5.1 Tree

- Each lesion is a node `gtv<n>` ahead of every other child of `brain`.
  It wins over cortex, sulci, white matter, the hippocampi and the
  posterior-fossa structures wherever it lies. Its child is the necrotic
  core.
- The oedema is a single node `edema` (union of the lesions' oedema
  spheres). It is the last child of `white_matter` and of `cerebellar_wm`:
  ventricles and deep nuclei win over it, the lesions win over it (being
  earlier, higher up), and it only exists in white matter.
- **Dynamic keys.** `Node` keys and names are `&'static str` today. Lesions
  need generated ones (`gtv12`, `GTV12`), so they change to
  `Cow<'static, str>`. `StructureInfo` already holds `String`s.
- **Cost:** a lesion is a displaced sphere with a small box. Points outside
  every lesion box pay one box test per lesion. Target: 20 lesions add at
  most 5 % instructions to the seed-0 1 mm render (plan 58 §13.14 method).
  If they add more, group the lesions under one container node whose shape
  is the union.

### 5.2 ROIs

- `GTV1` … `GTVn`, following TG-263's target naming: target type, an
  optional classifier, then an enumerator with no underscore for spatially
  distinct targets (its examples: `PTV1`, `PTV2`, `GTVp1`, `GTVp2`).
  TG-263's classifiers are p, n, sb, par, v and vas. None of them means
  "metastasis": metastases are not primary (`p`) and `par` is not
  established for them. So no classifier is used. In random mode the
  lesions are numbered by decreasing diameter, so `GTV1` is the largest;
  in defined mode they keep list order. ROI colours are shades of red, one
  per lesion.
- No combined ROI over all lesions (decided).
- Keys follow the names: `gtv1` … The SEG exporter's laterality split
  (`_l`/`_r`) never applies to them.
- `Edema`: an ROI, not TG-263 (TG-263 has no oedema name).
- The `Brain` ROI contains the lesions, as a subtree. "Brain minus GTV" is
  a derived structure in the planning system and is not exported.

### 5.3 Export

- **RTSTRUCT:** RT ROI Interpreted Type `GTV` for the lesions, `ORGAN` for
  the oedema. Codes per PS3.3 C.8.8.8.3:
  - **Category:** (130041, DCM, "RT Target") (CID 9580).
  - **Identification code:** (228791009, SCT, "GTV") from CID 9534.
  - **Therapeutic Role Category** (3010,0064) and **Therapeutic Role
    Type** (3010,0065): the same pair, per Table C.8.8.8.3.1-2.

  M3 looked these up in PS3.3/PS3.16 2026d; the draft's "130043" is
  "RT Geometric Information". They are recorded in `codes.rs`.
- **SEG:** category "Morphologically Abnormal Structure" (SCT 49755003,
  CID 7150), type (14799000, SCT, "Neoplasm, Secondary") (CID 7159).
  Oedema: (79654002, SCT, "Edema") (CID 7159); the draft's 267038008 is
  not in the context group. The oedema's RTSTRUCT observation carries the
  same codes.
- The export dialog's ROI selection is unchanged: the lesions are ROIs
  like any other.

---

## 6. Form

A new collapsing section **Brain metastases** in the phantom tab:

```
Brain metastases
  (•) None   ( ) Random   ( ) Defined
  ── Random ──────────────────────────────────────────
  Count            [  5 ]
  Diameter         [ 3.0 ] – [ 40.0 ] mm
  Oedema           [ 1.0 ] ×
  [Reroll]  [Convert to defined]        Placed 5 of 5
  ── Defined ─────────────────────────────────────────
   #   x (mm)   y (mm)   z (mm)   Ø (mm)  Haem.  Oedema
   1   [ 30.0]  [ 10.0]  [ 35.0]  [ 12.0]  [ ]   [auto]  [×]
   2   …
  [Add lesion]
```

- **Reroll** draws a new `RandomMetastases::seed`.
- **Convert to defined** copies the placed lesions (positions, diameters,
  drawn haemorrhage and oedema) into the defined list and switches to
  Defined. This is the way to start from a random set and adjust it.
- **Add lesion** adds a 10 mm lesion in the left frontal white matter
  (30, −30, 30), a position always inside the brain.
- Placement warnings show under the section after each preview.
- The usual deferred-change pattern applies (CLAUDE.md conventions). The
  recipe JSON carries everything, so a saved recipe reproduces the lesions.

---

## 7. Steps

| Step | Content | Done when |
|---|---|---|
| M1 | `Metastases` params with serde defaults; placement (§4) as a pure function of the brain's shapes and the params; `Anatomy::warnings` | Placement tests (§8) green; old recipe JSON loads with no lesions |
| M2 | `Cow` keys in `Node`; tissues `Tumor`, `Necrosis`, `Hemorrhage`, `Edema` with HU; lesion and oedema nodes; render tuning with `render_slices` (new `PHANTOM_METS` env var: count, for quick looks) | Landmark and culling tests green; cost target of §5.1 met |
| M3 | Export: interpreted type, codes for RTSTRUCT and SEG, looked up in the standard | Round-trip tests check type and codes |
| M4 | Form section (§6); check that the viewer's cursor readout shows patient coordinates | Manual checklist (§9) |
| M5 | Plan-58 cross-reference, user documentation in `doc/` | — |

---

## 8. Tests

- **Placement:**
  - deterministic;
  - every lesion inside the brain within the 0.8 rule, clear of ventricles
    and of other lesions;
  - diameters within min and max;
  - the region split over 2000 lesions within a few percent of 80/15/5;
  - raising the count keeps the earlier lesions.
- **Crowding:** 100 lesions of 40 mm report fewer placed, never loop
  forever, finish in under a second.
- **Labels:** a defined lesion at a known point labels `gtv1` there. Its
  voxel volume at 1 mm is within 10 % of the sphere's. Oedema appears in
  white matter next to it, never in cortex or ventricles.
- **Culling:** the existing uniform-ball and acceleration tests run on a
  phantom with 20 lesions.
- **Export:** SEG and RTSTRUCT round trips with lesions: names `GTVn`,
  interpreted type `GTV`, codes.
- **Recipes:** serde round trip of all three modes; old recipe loads as
  `None`.

---

## 9. Manual check (M4)

1. *Tools → Generate Phantom*, Brain metastases → Random, defaults,
   Preview. Five round lesions in the brain, mostly at the grey–white
   junction, with darker oedema fingers in the white matter around them.
   The largest has a darker core.
2. ROI list: `GTV1` … `GTV5` (largest first) and `Edema`. Brain still
   contains them.
3. Count 6: the five stay, one appears. Reroll: all move.
4. Count 100, diameter 30–40 mm: the status line says how many fit.
5. Convert to defined: the same lesions appear as rows. Change one's
   diameter and position; Preview shows the change.
6. Export with RTSTRUCT and reopen: the lesions are `GTV` structures.
   Their centres, read with the viewer's cursor, match the typed
   coordinates.
7. Save the recipe, load it: the same lesions. Load a recipe from before
   this plan: no lesions. (It does show the anatomy v5 → v6 notice, from
   the slimmer neck that came after this plan, not from the lesions.)

---

## 10. Decisions

- **ROI naming:** TG-263 target naming, `GTV1` … `GTVn` (§5.2).
- **No combined ROI** over all lesions.

---

## 11. Implementation notes

- **Code:** `crates/phantom/src/anatomy/metastases.rs` (params, placement,
  nodes); `brain.rs` (`Deep`, `hull`, `falx_shape`) and `fossa.rs`
  (`Fossa`) expose the shapes the tree and the placement share;
  `Anatomy::lesions`, `Anatomy::warnings` and `anatomy::place_lesions` (the
  placement without building the tree, for the form). App:
  `phantom_export/codes.rs`, `rtstruct.rs`, `model/phantom.rs`
  (`interpreted_type`), `ui/phantom_tab/metastases.rs`.
- **One `Edema` ROI under two parents.** The oedema is a node under
  `white_matter` (`edema`, the ROI) and one under `cerebellar_wm`
  (`edema_cerebellum`, not an ROI). `StructureInfo::part_of` links the
  second to the first, and `roi::in_subtree` counts it into that ROI.
  `Node::part_of` resolves the key once the whole tree is built.
- **Targets** are marked by `StructureInfo::target` (`Node::target`), not
  by their key; the exporter and the viewer type them `GTV` from it.
- **Placement details** beyond §4:
  - Region tests: the cerebrum keeps `r + 2` mm above the posterior fossa;
    a cerebellar lesion's centre is outside the brainstem; the 0.8 rule is
    applied to the region's own shape (cerebellum, brainstem) and to the
    hull. The avoided shapes are the ventricles (incl. the fourth), deep
    nuclei, hippocampi, the suprasellar cistern, the cisterna magna, the
    falx and the tentorium — dura that would otherwise cut a lesion.
  - The junction rule uses depth below the region's own surface; it does
    not apply in the brainstem.
  - A region cap below the minimum diameter is raised to the minimum, so
    diameters always stay within min–max.
  - Diameters, centres and oedema margins are rounded to 0.1 mm: `powf`
    may differ in the last bit between platforms, a rounded value
    practically never does.
  - Once a lesion finds no room at the minimum diameter in a region, later
    lesions as large are skipped there at once: 100 lesions of 40 mm are
    placed (as many as fit) in well under 0.1 s.
  - Lesion shape noise is seeded from the lesion's own numbers, so
    "Convert to defined" reproduces each lesion exactly. Its amplitude is
    0.1 r (Perlin values mostly stay within ±0.5, so the visible bumps are
    about the planned 8 %).
  - Defined lesions with `edema_mm: None` draw the margin from a hash of
    the lesion and `RandomMetastases::seed`.
- **HU** (`TissueTable` defaults): tumour 40 (texture 3), necrosis 15,
  haemorrhage 65 (texture 4), oedema 18.
- **Cost** (seed 0, 1 mm, `render_slices`, `perf stat -e instructions`):
  250.96 G without lesions, 249.95 G with `PHANTOM_METS=20`. Lesions
  replace sulcal evaluation where they sit, which outweighs the box tests;
  the target of §5.1 is met without a container node. Placement of 20
  lesions adds ~0.4 s to `Anatomy::build`.
- **Form:** placement runs on a worker whenever the anatomy or the lesion
  settings change, so "Placed n of m" and the warnings show before a
  preview, not only after one. Changing the anatomy seed keeps the lesion
  settings; *Reset parameters* does too. Recipes are clamped to the §3
  limits on load.
- **Also fixed in M3:** the External ROI's category was (130405, DCM,
  "External Body Model"); 130405 is "Patient-Attached Dose Control
  Object". It is now 130047 (Table C.8.8.8.3.1-1).
- **Viewer coordinates:** the value readout at the cursor
  (`show_value_tooltip`) maps through `voxel_to_patient` with the volume
  origin, which for a phantom is its grid origin in patient mm. So it
  shows the phantom frame, the numbers §3 asks for.
- **Viewer mesh fix (found in M4):** lesion ROIs showed holes at opposite
  poles in 3D and gaps in their MPR outlines. The phantom's ROI masks are
  cropped to their occupied voxels, so a sphere touches its mask's edge at
  six poles; `build_sdf_from_mask` treated nothing beyond the array as
  empty, the field never crossed zero there, and marching tetrahedra left
  those caps open. It now pads the grid with one empty voxel per side
  (test `tightly_cropped_seg_mask_gives_a_closed_mesh`). This also closes
  SEG segments from files whose frames stop at the segment.
