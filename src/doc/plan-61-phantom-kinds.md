# Plan 61 — Phantom kinds: cranial, thoracic, pelvic, geometric

Status: **G0–G4, X1 and X5 implemented** (§13); X2–X4, X6 and X7 open.
The abdominal kind of the first draft was re-evaluated on 2026-11-15
(§12.1) and **replaced by a thoracic and a pelvic kind** (§6, S/T/P
steps in §10), not started. Plan 58's P9 has landed; the X
steps (§10) build on it. Extends `plan-58-procedural-phantom.md` (the cranial
phantom, its renderer, export and §7.4 / P9). Brings in the Python tool
**virtual-ct** (`/mnt/data/dev/forgejo/virtual-ct`, "Virtual Phantom CT
Generator", IHE-RO open source tooling) as a geometric kind of phantom, and
defines two new body-region phantoms, thoracic and pelvic.

See also: plan 58 §4 (SDF tree, subtree ROIs), §5 (renderer), §7.4 (export
grid and HDSS), §13 (what the code does today); plan 60 (lesions, the
pattern for targets); plan 48 (hole convention); plan 54 (tab ids).

---

## 1. Goal and non-goals

### 1.1 Goal

*Tools → Generate Phantom…* lets the user choose what to generate:

| Kind | What it is | Source |
|---|---|---|
| **Cranial** | the procedural head and neck that exists today | plan 58, 59, 60 |
| **Thoracic** | a procedural lower neck and chest: lungs with nodules, mediastinum, chest wall | new, defined here (§6.2–6.4) |
| **Pelvic** | a procedural male pelvis: prostate target, bladder, rectum, bony pelvis | new, defined here (§6.5–6.7) |
| **Geometric** | a box "body" with geometric inserts (sphere, cuboid, cylinder, cone, frustum, pyramid, truncated pyramid, torus), each with its own HU | ported from virtual-ct (§5) |

All four share the renderer, the preview tab, the recipe and the DICOM
export. The export gets the virtual-ct features that plan 58 does not have
yet (§7): free export resolution, gantry tilt (sheared stack),
frame-of-reference rotation (with a spatial registration back to the
unrotated frame), HDSS and BRTO structure sets in one export, and a dummy
RT Plan with an RT Dose.

**Purpose** stays plan 58's: test data for software. The geometric kind is
for checks where the expected answer must be known exactly: TPS import of
HDSS structure sets, contour and volume accuracy, partial volume, oblique and
sheared geometry, dose-grid alignment. The anatomical kinds are for realistic
workflows.

### 1.2 Non-goals

- No Python at runtime. virtual-ct is a reference and a source of test
  cases, not a dependency. Its features are ported to Rust.
- Feature parity with virtual-ct's *viewer* is not a goal. The app's MPR is
  the viewer. Overlays of the internal and export grid lines (its
  *Settings* dialog) and a dose overlay in the preview tab come later
  (§12).
- Thorax and pelvis: no abdomen between them (no liver beyond its dome,
  no kidneys, no bowel anywhere), no contrast phases, no breathing motion
  or 4D CT, no female pelvis in v1 (extension points in §6.10).
- No editor where shapes are placed with the mouse. Shapes are entered as
  numbers, as in virtual-ct.

---

## 2. virtual-ct in brief

PySide6 + numpy + pydicom, about 5 k lines. Read for this plan:
`geometry/*`, `sampling.py`, `project_mgmt.py`, `contour_utils.py`,
`dicom.py`, `rtss_exporter.py`, `rtdose_exporter.py`, the export dialogs.

- **Model.** `PhantomModel` = a body box (`body_size`, default 200 × 200 ×
  150 mm, `body_hu` 0) centred on patient (0, 0, 0), plus an ordered list of
  shapes. Background outside the body is −1000 HU.
- **Shapes.** `Shape { name, center, hu_value, rotation (3×3, local→world),
  color, visible }` and per type: Sphere (r), Cuboid (size xyz), Cylinder (r,
  h), Cone (r, h; base at −h/2, apex at +h/2), ConeFrustum (r_bottom, r_top,
  h), Pyramid (w, d, h; rectangular base at −h/2), TruncatedPyramid (bottom
  w × d, top w × d, h), Torus (R, r; about local z). Each answers
  `inside_local(x, y, z)` (closed) and `bounding_radius()`.
- **Painting.** Shapes are painted in list order; a later shape overwrites an
  earlier one. Partial volume: a voxel whose corners and centre disagree is
  sub-sampled on a regular 4³ lattice, and its value is blended
  `v += frac · (hu − v)`. No PSF, no noise.
- **Grids.** Every grid is 512 × 512 and **centred**: voxel (k, r, c) lies at
  `center + axes · [(c − (nx−1)/2)·sx, (r − (ny−1)/2)·sy, (k − (nz−1)/2)·sz]`.
  - *Internal* grid: internal spacing (xy, z) from the project; nz covers
    the body.
  - *Export* grid: pixel spacing, slice thickness, CT z length, gantry
    tilt, frame-of-reference rotation (dialog *Export Resolution*, not saved
    in the project).
  - `aligned_slice_count` picks nz's parity so every CT slice centre is an
    internal plane when the CT thickness is a whole multiple of the internal
    spacing.
- **Gantry tilt** = a sheared stack: image rows/columns tilted about X,
  slices stepping along patient Z. `GantryDetectorTilt` is written.
- **Frame-of-reference rotation** about X: `patient = Rx(θ) · phantom`. The
  images stay axial; the phantom appears rotated. Meant for registration
  tests (an unrotated and a rotated export).
- **Export** (one action):
  - CT: signed, rescale intercept −1024; window = the viewer's window, or
    automatically from the material HUs (`window_for_materials`).
    `SyntheticData YES`, `QualityControlSubject YES`,
    `ContentQualification RESEARCH`.
  - **HDSS RTSTRUCT**: contours on the internal grid's planes with ROI-level
    Source Pixel Planes Characteristics, no Contour Image Sequence, and a
    Source Series Information Sequence. Two plane orientations: the
    images' orientation (tilt and rotation included), or **the shape's own
    frame** (planes perpendicular to the shape's local z, centred on the
    shape).
  - Optional **BRTO RTSTRUCT** next to it: contours on the CT image planes,
    one image reference each.
  - Optional **RT Plan + RT Dose**. The plan is a dummy: RT General Plan,
    geometry PATIENT, Referenced Structure Set, one Dose Reference per insert
    (TARGET, QA, 1 Gy), no beams, no fraction group. The dose is multi-frame,
    512² axial in patient space at the internal spacing, frames aligned to
    the CT slice centres, 1 Gy where a voxel centre is inside a visible
    insert, 0 elsewhere. With BRTO enabled, a second plan + dose pair
    references the BRTO set.
  - ROIs: one per visible shape plus the body. Each ROI is the shape's
    **own occupancy**, not what is left visible after later shapes paint over
    it. Body → `EXTERNAL`, inserts → `ORGAN`.
- **Contours**: *interpolated* (matplotlib marching squares at 0.5; keeps
  only the longest path per slice, so holes and second islands are dropped),
  *crack* (pixel-edge staircase) or *none*.
- **Project file** `*.vct.json`: `{ patient {name, id, sex}, spacing {xy, z},
  shapes [ {type, name, center, hu_value, rotation, visible, color, …type
  fields} ], windowing {center, width} }`. A `PhantomBody` entry in
  `shapes` sets the body size and HU.
- UIDs: root `1.2.826.0.1.3680043.10.1728` + random, or a root the user
  types in. Every export gets a new study and frame of reference.

### 2.1 What maps where

| virtual-ct | Here | Notes |
|---|---|---|
| shapes, body, background | `phantom::geometric` → SDF tree (§5.2) | exact SDFs; same renderer as the head |
| list order: later paints over earlier | sibling order reversed (first sibling wins in the tree) | §5.3 |
| ROI = shape's own occupancy | new ROI rule `Own` next to plan 58's `Subtree` (§4.3) | overlaps stay overlaps |
| 4³ regular supersampling, no PSF/noise | `CtParams::supersample`, `Kernel::None`, noise 0 as the geometric defaults | §4.4 |
| internal grid (512², centred) | internal grid, **centred** for the geometric kind (§7.2) | covers the body, not fixed at 512² |
| export resolution dialog | P9 export grid + a *Custom* preset (§7.2) | revises P9's "presets only" |
| gantry tilt | P9 *Sheared* geometry (step 9.6) | same definition |
| frame-of-reference rotation | new *pose* of the phantom (§7.3) | all kinds; plus a REG object, which virtual-ct does not write |
| HDSS + optional BRTO | P9 profiles, **both in one export** allowed (§7.4) | revises P9's "one per export" |
| object-oriented HDSS planes | geometric kind only (§7.4) | P9 dropped it for anatomy, and the reason does not hold for shapes |
| RT Plan + RT Dose (1 Gy in every insert) | new (§7.5), dose **per shape** (default 1 Gy) | revises plan 58 §1.2's non-goal |
| interpolated / crack contours | existing tracer (all loops, holes kept) + a *pixel edges* style (§7.6) | the longest-path-only behaviour is not ported |
| auto window from materials | preview and export window of the geometric kind | |
| `QualityControlSubject`, `ContentQualification` | written for the geometric kind (§7.7) | settles plan 58 open point 1 for this kind |
| `.vct.json` | not supported: the recipe is the only file format (§5.5) | import/export existed (G3) and was removed |
| root UID field | optional UID root in the export settings (§7.7) | |

---

## 3. Layout

The crate stays one crate with no GUI and no DICOM (CLAUDE.md rule). It gains
two modules and makes the head one kind among others:

```
crates/phantom/src/
  model.rs        Phantom: built tree + bounds + seed + pose + warnings (§4.1)
  anatomy/        the head (PhantomParams, head.rs, brain.rs, …) plus, shared
                  by every body region (§6.1): common.rs (Frame, plane,
                  flat_tube, Layer), spine.rs (vertebrae, discs, canal),
                  lesions.rs (host-organ placement; metastases.rs becomes
                  the cranial adapter)
  anatomy/thorax/ mod.rs (ThoraxParams, build), wall.rs (envelope, muscles,
                  ribs, sternum), lungs.rs (lungs, airway, nodules),
                  mediastinum.rs (heart, vessels, oesophagus) (§6.2–6.4)
  anatomy/pelvis/ mod.rs (PelvisParams, build), bones.rs, organs.rs
                  (bladder, prostate, rectum, targets) (§6.5–6.7)
  geometric.rs    GeometricPhantom, ShapeSpec, ShapeKind → tree (§5)
  sdf.rs          + Torus, CappedCylinder, CappedCone primitives (§5.2)
  tissue.rs       + thoracic and pelvic tissues, appended (§6.8)
src/model/phantom.rs        PhantomRecipe gets PhantomKind (§4.2)
src/ui/phantom_tab.rs       kind selector; per-kind sections move to
src/ui/phantom_tab/{cranial,thoracic,pelvic,geometric}.rs
src/app/phantom_export/     + rtplan.rs, rtdose.rs, reg.rs; export grid, pose, profiles
```

`anatomy` keeps its name: renaming it would touch every head file for no
gain. Its public `Anatomy` type becomes a thin builder that returns a
`Phantom` (§4.1).

---

## 4. Making the phantom kind-independent (G0)

### 4.1 `Phantom`

Today `CtRenderer::render(&Anatomy, …)` reads `anatomy.params().seed` and
`anatomy.tree()`. Both are head-specific only by type. New:

```rust
pub struct Phantom {
    tree: StructureTree,
    bounds: Aabb,
    seed: u64,              // textures, jitter, noise key; geometric: 0
    pose: Pose,             // identity unless rotated (§7.3)
    warnings: Vec<String>,
    lesions: Vec<Lesion>,   // head only; empty elsewhere
}
```

- `Anatomy::build(&PhantomParams) -> Phantom`,
  `thorax::build(&ThoraxParams) -> Phantom`,
  `pelvis::build(&PelvisParams) -> Phantom`,
  `GeometricPhantom::build(&self) -> Phantom`.
- The renderer, `render_labels` (P9), `roi_masks` and the bound grids take
  `&Phantom`.
- **Acceptance for G0:** the cranial render is byte-identical before and
  after (a hash test at 4 mm, seeds 0 and 1, recorded before the refactor).

### 4.2 Recipe

```rust
pub struct PhantomRecipe {
    pub name: String,
    pub kind: PhantomKind,          // was: anatomy: PhantomParams
    pub grid: GridPreset,           // the internal grid (P9)
    pub ct: CtParams,
}
pub enum PhantomKind {
    Cranial(PhantomParams),
    Thoracic(ThoraxParams),
    Pelvic(PelvisParams),
    Geometric(GeometricPhantom),
}
```

- Serde: externally tagged (`"kind": {"Cranial": {…}}`). A recipe without
  `kind` but with `anatomy` is an old cranial recipe and loads as
  `Cranial` (a custom `Deserialize` through a legacy shadow struct, plus a
  test with a recipe saved today).
- The fingerprint covers the kind. A cranial recipe keeps its current
  fingerprint: hash the legacy layout for `Cranial`, so deterministic UIDs
  and the preview tab identity of existing phantoms do not change (test).
- Each kind has its own version: `ANATOMY_VERSION` (head),
  `THORAX_VERSION`, `PELVIS_VERSION`, `GEOMETRY_VERSION`. The upgrade notice
  (`upgrade_anatomy`) works per kind.

### 4.3 ROI rule

`StructureInfo` gets `roi_rule: RoiRule`:

- `Subtree` (default, plan 58 §4.2): the voxels whose label is in the
  subtree. One label volume gives every ROI.
- `Own`: the voxels whose centre is inside the node's **own SDF**, whatever
  label wins there. Used by geometric shapes, so a sphere half covered by a
  later cuboid still has a whole sphere as its ROI, as in virtual-ct. It is
  the only way overlapping inserts get correct HDSS contours.

`roi_masks` evaluates `Own` nodes directly, cropped to the node's box. That
is cheap for analytic shapes. The label volume stays "deepest wins"
(structure index identity is untouched: one `StructureInfo` per node, fixed
order). SEG segments may overlap (binary SEG allows it); RTSTRUCT ROIs may
overlap anyway.

### 4.4 Materials and sampling

- **Fixed HU per structure.** `StructureInfo::hu: Option<f32>`. When set,
  the sampler uses it instead of the tissue table and applies no texture.
  Every geometric shape and its body use it. The sampler's per-label lookup
  becomes `label → (HU, texture)` built once, so the per-sample cost does
  not change.
- **`Kernel::None`**: no PSF. Appended to `Kernel` (serde by name, so old
  recipes are unaffected). Written as ConvolutionKernel `NONE`.
- **`CtParams::supersample: Supersample`**: `Auto` (plan 58 §13: 2 × 2 × k,
  jittered) or `Regular(n)`: n³ on a regular lattice, no jitter, as in
  virtual-ct. The default is `Auto` for the anatomical kinds and
  `Regular(4)` for the geometric one, so its partial-volume values agree
  with virtual-ct's (§9).
- Partial volume is the mean HU of the samples, as now. virtual-ct blends in
  paint order (`v += f·(hu − v)`). The two agree wherever at most one
  shape's edge crosses a voxel, and differ by a few HU where two edges
  cross the same voxel. That is accepted and documented: the mean is the
  physically right value.

---

## 5. The geometric phantom

### 5.1 Recipe part

```rust
pub struct GeometricPhantom {
    pub body: BodyBox,             // size_mm [x, y, z], hu, name, color
    pub background_hu: f32,        // −1000
    pub shapes: Vec<ShapeSpec>,    // list order = virtual-ct paint order
}
pub struct ShapeSpec {
    pub name: String,
    pub kind: ShapeKind,
    pub center_mm: [f64; 3],       // patient mm, relative to the body centre
    pub rotation: [[f64; 3]; 3],   // local → world, row-major, as in .vct.json
    pub hu: f32,
    pub color: [u8; 3],
    pub visible: bool,
    pub dose_gy: f32,              // dose inside the shape (§7.5); default 1.0, 0 = no dose
}
pub enum ShapeKind {
    Sphere { r }, Cuboid { size: [f64; 3] }, Cylinder { r, h },
    Cone { r, h }, ConeFrustum { r_bottom, r_top, h },
    Pyramid { w, d, h }, TruncatedPyramid { w_bottom, d_bottom, w_top, d_top, h },
    Torus { major, minor },
    Ellipsoid { radii: [f64; 3] },   // not in virtual-ct; free here
}
```

- Shape dimensions and local frames are exactly virtual-ct's (cone and
  pyramids: base at local z = −h/2, apex or top at +h/2; torus about local
  z). A test per kind compares inside/outside against the Python definitions
  at sampled points (the formulas are copied into the test as comments).
- Origin: the body centre is patient (0, 0, 0), as in virtual-ct.
- The rotation is stored as the matrix, so an imported project is lossless.
  It is orthonormalised on load (a warning if it was off by more than
  1e-6).

### 5.2 Shapes as SDFs

New exact primitives in `sdf.rs`, Lipschitz 1, with box bounds:

| Shape | SDF |
|---|---|
| Sphere, Ellipsoid, Cuboid | existing (`sphere`, `ellipsoid`, `rounded_box` with rounding 0) |
| Cylinder | new `capped_cylinder(r, h)` |
| Cone, ConeFrustum | new `capped_cone(h, r_bottom, r_top)` (cone: r_top = 0) |
| Torus | new `torus(major, minor)` |
| Pyramid, TruncatedPyramid | intersection of half-spaces (base, top, four slanted sides) |

- The half-space intersection is exact inside and a lower bound outside,
  with Lipschitz 1. That is valid for culling (plan 58 §5.2), and nothing
  else needs exact outside distances for these shapes.
- Each shape is `Sdf::transformed(local → world)`. The rotation is applied
  once at build time (plan 58 §8: no trigonometry per sample).
- Tests: distance and gradient for the new primitives, sampled |∇f| ≤ L,
  box lower bound, as for the existing ones.

### 5.3 Tree

```
root
 ├─ shape n−1     (last in the list: wins where shapes overlap)
 ├─ …
 ├─ shape 0
 └─ body          (box, fixed HU, roi_rule Own, EXTERNAL)
```

- Shapes are top-level siblings, before the body. A shape may stick out of
  the body or lie entirely outside it, as in virtual-ct (it is painted on
  air there).
- Siblings are listed in **reverse** list order, because in the tree the
  first sibling wins. So the label at a point is the last visible shape
  containing it, as virtual-ct paints. The `StructureInfo` order (structure
  index identity) is the list order, not the tree order: body first, then
  shapes 0 … n−1. The tree builder gets an explicit "id order" for this.
- Hidden shapes are not built at all (no structure, no ROI, no dose), as in
  virtual-ct.
- `bounds` = body box ∪ shape boxes, plus a margin of one voxel.
- Seed: 0. Nothing in the geometric kind is random.

### 5.4 Defaults and templates

- A new geometric recipe starts with the body (200 × 200 × 150 mm, 0 HU)
  and one sphere (r 20 mm, 100 HU) at the centre.
- Templates (a combo box): *Empty body*; *One of each* (every shape kind in
  a ring, distinct HU); *Overlaps* (a sphere half inside a cuboid, a torus
  round a cylinder: checks the `Own` ROIs); *Thin and small* (a 1 mm
  cylinder, a 2 mm sphere: partial volume and contour limits).

### 5.5 `.vct.json` (removed)

- G3 shipped a `.vct.json` import and export (`model/vct_project.rs`). It
  was removed so that the phantom tab has **one** file format: the recipe
  JSON (`PhantomRecipe::to_json` / `from_json`), which holds every kind
  (`"kind": {"Cranial": …}` or `{"Geometric": …}`). *Load recipe…* and
  *Save recipe…* are the only file buttons. A virtual-ct project is no
  longer read; rebuild it from a template or enter its shapes.

---

## 6. The body-region phantoms: thoracic and pelvic (proposal)

Reshaped 2026-11-15 (§12.1): the upper abdomen of the first draft is
dropped. Two smaller kinds take its place, each a complete RT fixture on
its own, and neither has a bowel: the **thoracic** kind (lower neck and
lungs, for lung SBRT and mediastinal OAR sets) and the **pelvic** kind
(male pelvis, for prostate RT). The rectum stays in the pelvis: it is the
OAR prostate RT is about. No small bowel, no colon frame, in either kind.

Both are built like the head: outside in, a child shaped from its parent,
fat as the default filler, TG-263 names where they exist (to be verified
one by one, as for the head), SNOMED codes per structure in `codes.rs`.
Neither is an extension of the cranial field of view: a head-to-diaphragm
render would be four times the head, and lung or prostate test data has no
use for a head.

### 6.1 Shared groundwork (S steps, §10)

- **`anatomy/spine.rs`.** The neck keeps its vertebrae private and tied to
  its `Frame`, `spine_y`, `canal_y` and the cervical foramina (§12.1). A
  shared builder takes a `Level { z, body half sizes, spinous length and
  angle, transverse style }` with cervical (foramina), thoracic (costal
  facets, steep spinous processes) and lumbar (large bodies, flat spinous
  processes, no foramina) styles, plus the discs and the canal/cord
  stations, along a curve the kind supplies. The neck is ported to it with
  its output unchanged (the G0 hash test). `anatomy/common.rs` takes
  `Frame`, `plane`, `elliptic_cylinder`, `flat_tube`, `smooth_union_all`
  and the `Layer` field out of `head.rs`/`neck.rs`.
- **Lesion placement by host organ.** Plan 60's `metastases::Room` is the
  brain's hull, posterior fossa and brainstem. The placement (rejection
  sampling with clearance, surface reach, warnings) moves to a shared
  `anatomy/lesions.rs` over a `Host { inside: Sdf, keep_out: Vec<Sdf>,
  regions }`; the cranial adapter keeps plan 60's behaviour and tests. The
  thorax uses it for lung nodules (§6.3); the pelvis has no lesions.
- **Kind plumbing once for both:** `PhantomKind::Thoracic(ThoraxParams)` /
  `Pelvic(PelvisParams)`, `KindTag` (the *Abdominal* button becomes
  *Thoracic* and *Pelvic*), the hooks in `model/phantom.rs` (§7.7, §8),
  `interpreted_type` with a `CTV` arm (§7.5), and the two tab forms (seed,
  preset, parameter grid). Each kind starts as a placeholder (envelope,
  spine column, one organ ellipsoid) so the pipeline is proven before the
  anatomy.

### 6.2 Thoracic kind: scope

- Field of view: from the thoracic inlet (lung apices, lower pole of the
  thyroid, about **C7**) to the lung bases with the liver dome (about
  **T11**), ≈ 300 mm. `fov_superior_mm` reaches up to C5 for the brachial
  plexus roots; `fov_inferior_mm` down to L1 for the posterior recesses.
- Supine, head first, arms up (no arms in the field).
  **Origin: the carina** (x = 0 midline, y = 0 at the carina, z = 0 at its
  level). Midline, in every chest CT, and the landmark scans are matched
  on.
- Non-contrast, inspiration (the lungs at a parameterised inflation).

### 6.3 Thoracic kind: structures

| Group | ROIs | Modelling layers (no ROI) |
|---|---|---|
| Envelope | `External` | skin, subcutaneous fat, breasts (`sex` F: glandular `FattyGland` on the pectoralis) |
| Wall | `Chestwall_L/R` (ribs, intercostals and pleura as one layer, the TG-263 definition) | pectoralis, lateral layer (serratus, latissimus), erector spinae, trapezius at the top |
| Skeleton | `Vertebra_T1` … `_T12` (levels in the FOV, as the neck does), `Sternum`, `Clavicle_L/R`, `Scapula_L/R` (plates) | cortex/marrow, discs, ribs 1–12 as swept tubes with costal cartilage (inside `Chestwall`) |
| Canal | `SpinalCanal`, `SpinalCord` | CSF |
| Airway | `Trachea`, `Bronchus_L/R` (main and lobar bronchi, cartilage walls) | |
| Lungs | `Lung_L`, `Lung_R` | hilar vessels as two generations of swept tubes from the hila; fissures as thin fat sheets (optional, a parameter) |
| Mediastinum | `Heart` (with the pericardium), `A_Aorta` (ascending, arch, descending), `V_Venacava_S`, `A_Pulm` (trunk to the hila), `Esophagus`, `Glnd_Thyroid` (lower poles), `BrachialPlex_L/R` | pericardial and mediastinal fat, thymic remnant |
| Lower neck | `A_Carotid_L/R`, `V_Jugular_L/R` (only with a high `fov_superior_mm`) | sternocleidomastoid, strap muscles, scalenes |
| Below the diaphragm | `Liver` (dome only) | diaphragm, spleen and stomach domes as soft tissue |
| Targets | `GTV1` … : lung nodules (§6.1's host placement, host = each lung minus the hilar vessels and bronchi, regions *peripheral* / *central*, 5–50 mm, a noise-displaced sphere with an optional spiculation amplitude), 1 Gy each for the plan and dose | |

`Lungs` is not written: a TPS derives it, and a union ROI has no node of
its own in the tree.

**Shapes, briefly.** Envelope: a superellipse cross-section along z,
widest at the lower ribs, flatter at the back, with the fat as an inset and
the wall muscles as `Layer` fields under it (as the neck's extensors).
Ribs: `Sdf::tube` from each costovertebral joint, down and round to the
costal cartilage, the first seven to the sternum; the chest wall ROI is
their union blurred by a smooth union with the intercostal layer. Lungs:
an ellipsoid stack per side cut by the mediastinal half-space, the
diaphragm dome (a sphere cap, the right one higher) and the chest wall's
inner surface; the hila cut out for the vessels and bronchi. Heart: a
smooth union of two ellipsoids tilted left, anterior and inferior, the
pericardium an `offset` shell. Vessels: swept tubes along fixed station
tables with seeded variation. Trachea and oesophagus: the neck's station
tables continued, written against the thorax frame.

### 6.4 Thoracic kind: parameters (`ThoraxParams`)

`seed`, `version`, `sex` (breasts; written as PatientSex), `width_mm` (LR,
300–380), `depth_mm` (AP, 200–270), `subcutaneous_fat_mm` (5–35),
`lung_inflation` (0.8–1.2: lung volume and the diaphragm level),
`diaphragm_right_rise_mm` (10–30: the right dome over the left),
`heart_scale`, `aortic_arch_height_mm`, `kyphosis` (the spine's curve),
`fissures: bool`, `fov_superior_mm`, `fov_inferior_mm`, `lesions`
(as plan 60's `Metastases`: none / random (count, size range, region) /
defined list, with its own seed).

Presets: `adult_male`, `adult_female`, `slim`, `obese`, `emphysema`
(inflation 1.2, lung −900 HU, flat diaphragms).

### 6.5 Pelvic kind: scope

- Male pelvis for prostate RT: prostate, seminal vesicles, bladder,
  rectum, femoral heads, penile bulb. A female pelvis is an extension
  point (§6.10).
- Field of view: from the iliac crests (**L4**) to below the ischial
  tuberosities and the lesser trochanters, ≈ 240 mm; `fov_superior_mm` /
  `fov_inferior_mm` as the others.
- Supine, head first. **Origin: the top of the pubic symphysis** (x = 0,
  y = 0 there, z = 0 at its upper edge). The prostate sits just behind and
  above it, the femoral heads level with it.
- Non-contrast. Bladder and rectum filling are parameters (§6.7); two
  exports of one seed with different fillings are a deformable-registration
  fixture (§6.10), so the prostate's and the seminal vesicles' placement is
  driven by the two fillings from P2 on.

### 6.6 Pelvic kind: structures

| Group | ROIs | Modelling layers (no ROI) |
|---|---|---|
| Envelope | `External` | skin, subcutaneous and gluteal fat (thick), pelvic fat as the filler |
| Muscles | — | gluteus maximus/medius, iliopsoas, obturator internus, levator ani (a sling under the bladder and prostate), rectus and lateral abdominal wall at the top |
| Skeleton | `Bone_Pelvic` (ilium, ischium, pubis as one ROI), `Sacrum` (with the coccyx), `Femur_Head_L/R` (head and neck to the intertrochanteric line), `Vertebra_L4/L5` (levels in the FOV) | cortex/marrow, sacroiliac joints, L5–S1 disc, acetabular cartilage, proximal femoral shafts (no ROI) |
| Canal | `CaudaEquina` (lumbar canal and sacral canal as its ROI) | CSF |
| Urinary | `Bladder` (wall + urine, the subtree rule as the stomach was), `Urethra` (prostatic and membranous) | urine |
| Genital | `Prostate`, `SeminalVes`, `PenileBulb` | |
| GI | `Rectum` (wall + content), `Colon_Sigmoid` (a short stump above the rectum, closed) | content: gas, faeces, or empty |
| Targets | `CTV_Prost` (prostate + proximal seminal vesicles), `PTV_Prost` (the CTV grown by `ptv_margin_mm`), both with `target_dose_gy` | |

**Targets as `Own` ROIs.** The CTV and the PTV are the same shapes as the
organs they cover (plus a margin), so they cannot be subtree ROIs: the
labels belong to `Prostate` and `SeminalVes`. They are top-level nodes with
the `Own` rule (§4.3), built from the same SDFs (`union`, then `offset` for
the PTV), listed *after* every organ sibling so they claim no label of
their own except where the PTV margin reaches into fat, where their tissue
is fat and nothing changes in the image. The tree builder's restriction
(`Own` only on a top-level node with its own SDF) holds.
`interpreted_type` gets a `CTV` arm: a target named `CTV…` is `CTV`,
`PTV…` is `PTV`, any other target `GTV` (§7.5).

**Shapes, briefly.** Envelope: a superellipse, wide and flat, the gluteal
fat as a posterior bulge. Bony pelvis (the hard part, risk R1): the iliac
wings as thick shells of tilted ellipsoid sections (`shell`), the sacrum a
wedge with a curved anterior face and the sacral canal cut through it, the
pubic rami and ischia as `tube` arcs meeting at the symphysis, the acetabula
as spherical sockets (`subtract`) round the femoral heads; cortex as an
`inset`. Femurs: head sphere, neck `round_cone`, trochanters, a shaft cut
at the FOV. Bladder: an ellipsoid whose volume follows `bladder_fill`
(100–500 ml), rising above the symphysis as it fills and flattening the
prostate's superior face. Prostate: an ellipsoid (apex down) with the
urethra as a tube through it; seminal vesicles as two lobulated tubes
behind the bladder base. Rectum: a `flat_tube` behind the prostate,
diameter from `rectum_fill`, content by a noise threshold with gas on the
non-dependent (anterior) side.

### 6.7 Pelvic kind: parameters (`PelvisParams`)

`seed`, `version`, `width_mm` (LR, 320–400), `depth_mm` (AP, 200–280),
`subcutaneous_fat_mm` (8–45), `prostate_volume_ml` (20–80),
`bladder_fill` (0–1 → 100–500 ml), `rectum_fill` (empty / gas / faeces /
mixed) and `rectum_diameter_mm` (20–50), `femoral_head_radius_mm` (20–27),
`pelvis_tilt_deg`, `fov_superior_mm`, `fov_inferior_mm`,
`target_dose_gy` (0 = no targets; default 1 Gy), `ptv_margin_mm`
(0 = no PTV; default 5), `seminal_vesicles_in_ctv_mm` (the proximal length
included, default 10).

Presets: `adult_male`, `slim`, `obese`, `full_bladder_empty_rectum`,
`empty_bladder_full_rectum` (the registration pair).

### 6.8 Tissues (appended to `Tissue`)

| Tissue | HU (non-contrast) | Texture | Used by |
|---|---|---|---|
| `Lung` | −850 (−900 emphysema) | fine ridged noise at low amplitude, the vessels are shapes | thorax |
| `Liver` | 60 | low | thorax (dome) |
| `Urine` | 5 | none | pelvis |
| `Prostate` | 40 | low lobulated | pelvis |
| `Faeces` | mixed −400 … 50 | coarse noise with gas bubbles | pelvis (rectum) |
| `BowelWall` | 40 | none | pelvis (rectum, sigmoid, bladder wall) |

Existing tissues cover the rest: `Fat`, `Muscle`, `Blood` (heart
chambers and vessels), `Cartilage` (costal cartilage, bronchi),
`CancellousBone`, `CorticalBone`, `Disc`, `Csf`, `SoftTissue`,
`FattyGland` (breast), `Thyroid`, `Tumor`, `Air`.

### 6.9 Size and performance

At 1 mm the thorax's internal grid is about 380 × 270 × 300 ≈ 31 M voxels,
three times the head's, the pelvis about 400 × 260 × 240 ≈ 25 M. The head
previews at 1 mm in about 6 s (plan 58 §13.13), so 15–25 s here, with no
bowel to defeat the culling: the lungs, the fat and the bladder are large
uniform regions. *Quick* (2 mm) previews in a few seconds. Measure in S2
with the placeholders (R2).

### 6.10 Extension points

- Thorax: breathing (`inflation` already moves the diaphragm; an
  inhale/exhale pair of one seed as a deformable-registration fixture),
  contrast phases, `Breast_L/R` ROIs, lymph node stations, a
  head-and-neck-to-thorax stitch for cranio-spinal cases.
- Pelvis: a female pelvis (`Uterus`, `Cervix`, `Vagina`, no prostate),
  the bladder/rectum filling pair as a registration fixture (the presets
  exist from P2; the REG object is the viewer's deformable path), pelvic
  nodal `CTV_LN`, hip prostheses (a metal insert with a fixed HU, a
  metal-artefact fixture), a bowel bag above the bladder (dropped on
  purpose; if it ever comes back, as a textured region, never as loops).
- Both: lesions through the host placement (liver dome, bone metastases
  in the vertebrae and the pelvis).

---

## 7. Export: P9 for all kinds, plus the virtual-ct features

Plan 58 §7.4 (P9) is being implemented for the cranial kind. This plan
extends it to all three kinds and adds virtual-ct's features on top. Where it
changes a P9 decision, it says so. Anything P9 has fixed by the time the X
steps start takes precedence over this section's description of it.

### 7.1 What stays

The destinations (folder, zip, connection), `Header`/`ExportSet`, the CT
writer, SEG, the RTSTRUCT encoder, the codes table, the series numbering
(CT 1, SEG 2, RTSTRUCT 3, then 4+ for the new objects).

### 7.2 Grids

- **Internal grid** (the recipe): *Preview* 1 mm, *Quick* 2 mm, and new
  *Custom* (xy and z spacing), for an arbitrary internal spacing. For the geometric kind the internal grid is
  **centred** on the body centre (virtual-ct's convention), with
  `aligned_slice_count`'s parity rule. The anatomical kinds keep plan 58's
  bottom-anchored scheme. Both guarantee P9's property: with a whole-multiple
  spacing, every export slice centre is an internal plane.
  *As built (X1):* the parity rule is applied to the **export** stack, not to
  the internal grid. virtual-ct picks the internal count's parity from the
  export; here the internal grid is the recipe's reference (preview tab, HDSS
  planes) and must not move with export settings. It always has odd counts
  (a voxel on the body centre), and an export count goes up by one when its
  parity would put the slice centres between planes (§13.6).
- **Export grid**: P9's presets, with the field of view per kind (head 250
  mm, thorax and pelvis 400 or 450 mm from the habitus, geometric 512 ×
  pixel), plus
  **Custom**: pixel spacing, slice thickness = increment, z length, matrix
  512. This **revises P9** ("presets only"). virtual-ct users enter these
  numbers directly, and a preset list cannot hold every TPS test case.
- The form shows the export grid's size and warns when the slice centres
  miss the internal planes (P9).

### 7.3 Geometry and pose

P9's *Axial*, *Tilted* (rotated stack) and *Sheared (gantry tilt)* stay as
specified. virtual-ct's gantry tilt is P9's *Sheared*, with the same
definition (rows/columns tilted about X, slices along Z).

New: **Frame-of-reference rotation** (virtual-ct's FoR rotation about X; here
about X, Y and Z, X alone by default). The phantom is placed in patient space
rotated about its origin; the images stay axial.

- Implemented as the `Pose` of the `Phantom` (§4.1): every evaluation maps
  the point by the inverse rotation. It is applied to the export render, the
  label pass and the dose. The preview stays unrotated (it is the reference).
- **The frame of reference UID takes the pose.** P9 fixes the FoR per phantom
  so exports with different image grids share it. A rotated export puts the
  anatomy at different patient coordinates, so it must not claim the same
  frame of reference. Study and patient stay shared. With pose = identity,
  P9's rule is unchanged.
- *Rotation* and *Tilted* combine (rotate the phantom, then tilt the
  images); *Sheared* also combines with the rotation. The form allows any
  combination and shows the resulting IOP.

**Spatial registration (REG).** A rotated export also writes a rigid
Spatial Registration object (`phantom_export/reg.rs`, series 4+, `REG.dcm`)
that maps its frame of reference onto the **unrotated** one, the phantom's
P9 frame of reference (pose = identity). That frame exists whether or not an
unrotated export was ever written, because its UID comes from the phantom
alone, so a later unrotated export of the same phantom is registered
without rewriting anything.

- SOP class Spatial Registration Storage (1.2.840.10008.5.1.4.1.1.66.1),
  modality `REG`, in the shared study. The REG's own Frame of Reference UID
  is the unrotated one (the registered coordinate system).
- Registration Sequence, two items:
  1. Frame of Reference UID = unrotated, matrix = identity, type `RIGID`.
  2. Frame of Reference UID = the rotated export's, matrix = the 4 × 4 that
     maps a point in the rotated frame into the unrotated frame, i.e. the
     inverse of the pose (`p₀ = R⁻¹ · p`), type `RIGID`.
  The rotated CT series goes into item 2's Referenced Image Sequence (the
  CT images), so the REG is also linked to the images it registers.
- The direction is the classic mistake here (plan 51 has the same trap for
  deformable REG). The test goes through the app's own REG
  reader (`reg_worker`): a point in the rotated CT, mapped by the parsed
  registration, must land on the same anatomy in the unrotated frame (an
  insert centre within 0.01 mm).
- Form: *Write spatial registration to the unrotated frame* (default on),
  shown only when the rotation is not zero.
- In the viewer, opening the unrotated CT and the rotated one with the REG
  should overlay them aligned (plan 52's REG overlay). That is the manual
  check.

### 7.4 Structure set profiles

- **BRTO and HDSS may both be written in one export** (two RTSTRUCT series,
  e.g. `… RTSS BRTO 5 mm` and `… RTSS HDSS 1 mm`), as virtual-ct does. This
  **revises P9** ("one per export"). Both reference the same CT series, and
  comparing the two is the virtual-ct use case.
- HDSS plane orientation (form, geometric kind only):
  - *Image orientation* (default; P9): the internal grid's planes. For
    tilted/rotated exports, P9 keeps them axial in phantom space. virtual-ct
    tilts them with the images. Offer both: *axial* (P9) and
    *parallel to the images* (virtual-ct). The planes stay a stack along
    their own normal (Source Pixel Planes have one IPP and one spacing), so
    for a sheared CT they are tilted but not sheared, as in virtual-ct.
  - *Object orientation*: per ROI, planes perpendicular to the shape's local
    z through the shape's centre, at the internal spacing (virtual-ct's
    `use_object_orientation`). Each ROI then has its own Source Pixel Planes
    item. The body uses the image orientation. P9 dropped object orientation
    because an anatomy has no object frame; a geometric shape has one, and
    contours across a rotated cylinder's axis are a real TPS test.
- ROI-level SPPC per ROI is already read by `rtstruct_worker`
  (`has_roi_level_source_pixel_planes`), and oblique contour planes have
  been fixed in the viewer (commits 09ae91c, 924578f). Object-oriented
  planes differ per ROI: check that the unified structure model handles
  ROIs with different plane normals in one set (step G7).

### 7.5 RT Plan and RT Dose

This **revises plan 58 §1.2** ("no RT Plan or RT Dose"). virtual-ct writes
them, and a dose that is constant inside known volumes is the simplest DVH
and dose-import fixture there is.

- **Dose per shape.** Every geometric shape has `dose_gy` (default 1 Gy,
  virtual-ct's value; 0 = no dose, range 0–65 Gy). The body has no dose.
  Different values per shape give DVH tests with several dose levels.
- **Targets** are the structures with a dose > 0. Geometric: those shapes.
  Cranial: the GTVs of plan 60, when there are any, at 1 Gy (no per-lesion
  value in v1). Thoracic: the lung nodules (`GTV`, 1 Gy, §6.3). Pelvic:
  `CTV_Prost` and `PTV_Prost` at `target_dose_gy` (§6.6). With no targets,
  the checkbox is disabled with a tooltip.
- **ROI type.** A target is typed `PTV` (`RTROIInterpretedType`), an insert
  with no dose `ORGAN`, the body `EXTERNAL`. This departs from virtual-ct
  (`ORGAN` for every insert): a structure the RT Plan prescribes to is a
  target, and a TPS should see it as one. The plan-60 GTVs keep `GTV`; a
  target named `CTV…` is typed `CTV`, `PTV…` `PTV` (the pelvis, §6.6).
- **RT Plan** (`phantom_export/rtplan.rs`): as virtual-ct: RT General Plan
  (`RTPlanLabel PHANTOM_PLAN`, geometry PATIENT, Referenced Structure Set),
  RT Prescription with one Dose Reference per target (`VOLUME`, `QA`,
  `ACTUAL`, `TARGET`, Target Prescription Dose = the shape's dose,
  Referenced ROI Number). No beams, no fraction group.
- **RT Dose** (`phantom_export/rtdose.rs`): multi-frame, axial in **patient**
  space, at the internal spacing, covering the posed phantom, frames aligned
  to the CT slice centres (`aligned_slice_count`). Stored u16 with
  `DoseGridScaling 0.001` (1 mGy steps, so 65 Gy fits), `GY` / `PHYSICAL` /
  `PLAN`, Grid Frame Offset Vector, Referenced RT Plan. A voxel gets the dose
  of the **last** target in list order whose `Own` mask holds its centre,
  the same order that decides the label (§5.3), or 0. This is a label-only
  pass with the pose, without supersampling. Tilt and shear are ignored:
  dose frames must be parallel and stacked along their normal.
- With BRTO and HDSS both written: two plan + dose pairs, each plan
  referencing its own structure set (virtual-ct).
- Viewer side (**risk R3**): `rtplan_worker` drops plans without beams
  (`filter(|plan| !plan.beams.is_empty())`, two places). Check that the dose
  still opens, links to the structure set in the RT bundle, and that the
  dummy plan does not show up as a broken entry. If the bundle needs the
  plan, the filter gets an exception for prescription-only plans.

### 7.6 Contour style

The existing tracer (plan 58 §13.5) is kept: vertices halfway between pixel
centres, every loop, holes as nested loops. It is a superset of virtual-ct's
*interpolated* style, which keeps only the longest path per slice and so
loses a torus's hole and second islands. That loss is not ported.

New export option *Contour vertices*: *Smooth* (default, as now) or *Pixel
edges* (virtual-ct's *crack* style: a staircase along pixel boundaries). It
is a variant of the same tracer that emits pixel corners instead of edge
midpoints. It is useful for testing how a TPS rasterises contours that lie
exactly on pixel boundaries. Both keep the even-odd invariant (a pixel centre
is inside exactly when the pixel is set); a test checks it for both.

### 7.7 Headers and identity

- **Geometric kind**: `QualityControlSubject YES` and
  `ContentQualification RESEARCH` in every instance, besides
  `SyntheticData YES`: it is a QA phantom, and virtual-ct writes them.
  Patient defaults: `PHANTOM^<name>` (or `PHANTOM^GEOMETRIC`), ID
  `PH-<fingerprint>`, sex `O`.
  Window: from the materials (`window_for_materials`: centred on the HU
  range of body and inserts, width range × 1.2 + 100).
  `Manufacturer IHERO`, model `Phantom`, as for the other kinds.
- **Thoracic kind**: `PHANTOM^THORAX_<seed>`, `PT-<seed>`, sex from the
  params, body part `CHEST`; windows LUNG −600/1500, MEDIASTINUM 40/400,
  BONE.
- **Pelvic kind**: `PHANTOM^PELVIS_<seed>`, `PP-<seed>`, sex `M`, body
  part `PELVIS`; windows PELVIS 40/400, BONE.
- **Cranial**: unchanged. Plan 58 open point 1 stays open for the
  anatomical kinds.
- **UID root** (export settings, optional, all kinds): when set, UIDs are
  `<root>.<decimal of the hash>`, cut to 64 characters; otherwise `2.25.`
  as now. The derivation (hash of fingerprint, salt, role, index) does not
  change, so determinism holds.
- Series descriptions name the kind: `Geometric <name> CT 2 mm tilt 15°`,
  `Thorax seed 3 RTSS HDSS 1 mm`, `Pelvis seed 3 RTDOSE 1 mm`.
- SEG codes for geometric shapes: category "Physical object" and a generic
  type for a phantom insert. Pick them from CID 7150/7157 and check the
  values against the standard before use (as plan 58 §13.15 says for the
  vertebrae). RTSTRUCT: no RT ROI Identification Code for shapes;
  `RTROIInterpretedType` as in §7.5 (`EXTERNAL` body, `PTV` shapes with
  dose, `ORGAN` the rest).

---

## 8. The tab

- At the top, a **Kind** selector (four selectable labels: *Cranial*,
  *Thoracic*, *Pelvic*, *Geometric*). The tab keeps one state per kind, so
  switching back and forth loses no edits. The recipe's name field stays
  shared.
- Below it, per kind:
  - *Cranial*: today's form, unchanged.
  - *Thoracic*: seed + 🎲, preset, parameter grid (§6.4), and the lesion
    section of `phantom_tab/metastases.rs` reused for the lung nodules.
  - *Pelvic*: seed + 🎲, preset, parameter grid (§6.7) with the target
    dose and PTV margin in it.
  - *Geometric*:
    - Template combo.
    - Body: size x/y/z, HU.
    - Shape table (one row per shape: visible ☑, colour swatch, name, kind,
      HU, a one-line summary like virtual-ct's `describe()`), with *Add*
      (kind menu), *Duplicate*, *Delete*, *Up*, *Down*. Order matters (the
      later shape wins) and the table says so in a hint.
    - Editor for the selected row: name, kind (changing it keeps centre,
      HU, rotation), centre x/y/z, the kind's dimensions, HU, colour,
      dose (Gy, default 1; 0 = none), rotation as *rotate by …° about X / Y / Z* buttons on top of
      the stored matrix plus *Reset rotation*, and the matrix shown
      read-only. These are virtual-ct's incremental rotations.
- Shared sections: internal grid, CT (kernel incl. *None*, noise,
  supersampling), **Preview**, Export (§7).
- Defaults per kind: geometric → kernel *None*, noise 0, `Regular(4)`;
  thoracic and pelvic → *Standard*, noise 8 HU (a larger body is
  noisier).
- Preview tab label: `Phantom <seed>` (cranial, as now), `Thorax <seed>`,
  `Pelvis <seed>`, `Geometric <name>`. Initially visible ROIs: cranial as
  now; thoracic `External`, `Lung_L/R`, `Heart`, `SpinalCord`, the GTVs;
  pelvic `External`, `Prostate`, `Bladder`, `Rectum`, `Femur_Head_L/R`,
  `CTV_Prost`; geometric all.
- Preview window: brain 40/80, thorax LUNG −600/1500, pelvis 40/400,
  geometric from the materials.
- egui rules from CLAUDE.md: shape edits are collected during the frame and
  applied after the table closure returns; table rows keep stable ids
  (`id_salt` from a per-shape serial number, not the row position, since
  rows move).

---

## 9. Testing

Machine-independent, no fixture paths (CLAUDE.md).

- **G0**: cranial render hashes unchanged; old recipe JSON loads as
  `Cranial` with the same fingerprint.
- **Shapes** (`cargo test -p phantom`): each kind's SDF against virtual-ct's
  `inside_local` at random points (formulas transcribed in the test);
  distance/gradient/Lipschitz; rotated shapes; overlaps: label = last shape,
  `Own` ROI = whole shape.
- **Partial volume**: a sphere of r 20 mm at 1 mm with `Regular(4)`: total
  HU excess / insert contrast ≈ the analytic volume within 0.5 %; a
  cuboid aligned with voxel faces gives no partial voxels.
- **Ports of virtual-ct's tests**: `test_geometry_alignment` (a shape at
  (0, 0, 0) is centred on patient (0, 0, 0) in the exported CT, for odd and
  even counts), `test_grid_alignment` (parity rule), `test_torus`,
  `test_rtss_sd_export` (BRTO contours on their image planes, one
  reference each), `test_rtss_source_series`, `test_rtdose_export` (dose
  frames on CT slice centres, each target exactly at its own dose, the later
  shape's dose where two overlap, 0 for `dose_gy = 0`, rotation respected),
  `test_ct_windowing` (auto window).
- **ROI types**: body `EXTERNAL`, shapes with dose `PTV`, without `ORGAN`;
  every Dose Reference points at a `PTV` ROI with its dose.
- **Round trips** through the app's own parsers, as P2/P3 do: CT,
  SEG, BRTO and HDSS (image and object orientation), RT Dose through
  `dose_worker`'s parser.
- **Pose**: a rotated export's contours equal the unrotated ones mapped by
  the rotation (within ½ voxel); FoR UIDs differ, study UIDs match.
- **REG**: parsed by `reg_worker`, item 2's matrix maps an insert centre in
  the rotated frame onto the unrotated one (within 0.01 mm); the REG's frame
  of reference equals an unrotated export's; no REG for rotation 0.
- **Reference comparison against virtual-ct (opt-in; not implemented, and would need the `.vct.json` import removed in §5.5)**: with `VCT_REFERENCE_DIR`
  set to a folder exported by virtual-ct from a `.vct.json` in the same
  folder, import the project, export with the same settings and compare:
  CT geometry exactly, HU within 2 (partial-volume order, §4.4), every
  BRTO/HDSS contour within ½ pixel, dose voxels exactly. No-op when unset.
- **Spine module (S0)**: the cranial render hashes are unchanged after the
  neck moves onto it (the G0 test).
- **Lesion host (S1)**: plan 60's placement tests pass unchanged through
  the cranial adapter; lung nodules lie inside their lung, clear of the
  hilum, and are never placed in the pelvis (no host).
- **Thorax**: like plan 58's head: landmarks (carina at the origin, the
  right dome above the left), closed shells (ribs, vertebrae, sternum),
  volume ranges for 2–3 seeds at 4 mm (each lung 1.5–3.5 L at inflation
  1, heart 0.5–0.9 L), the lungs do not touch (mediastinum between them),
  `#[ignore]` 20-seed run.
- **Pelvis**: landmarks (symphysis at the origin, femoral head centres
  level with it), closed bone shells (ilium, sacrum, femoral heads), the
  acetabulum encloses the head without touching it, volumes (prostate at
  `prostate_volume_ml` within 10 %, bladder follows `bladder_fill`),
  `CTV_Prost` = prostate ∪ proximal vesicles exactly (the `Own` mask),
  `PTV_Prost` ⊇ CTV grown by the margin, both typed `CTV`/`PTV` in the
  export with the plan's dose references pointing at them, two fillings
  of one seed move the prostate; `#[ignore]` 20-seed run.
- **Manual GUI checklists** per 👁 step (§10).

---

## 10. Implementation order

Plan 58's three rules hold: infrastructure before anatomy, outside in,
parameters grow with the anatomy. Each step ends green (`cargo build`,
`cargo clippy --workspace --all-targets`, `cargo test --workspace`) and is its
own commit. 👁 = manual GUI check by the user.

### G: generalisation and the geometric kind

| Step | Content | Done when |
|---|---|---|
| G0 ✅ | `Phantom` (§4.1), `PhantomKind` in the recipe with legacy load (§4.2), `RoiRule`, fixed HU, `Kernel::None`, `Supersample` (§4.3–4.4). Tab gets the kind selector with only *Cranial* enabled | Cranial hashes and fingerprints unchanged; old recipes load |
| G1 ✅ | New SDF primitives; `geometric.rs` (§5.1–5.3); `Own` ROI masks | Shape tests, overlap tests, partial-volume test |
| G2 ✅👁 | Geometric section of the tab (§8), templates, preview, auto window | Shapes appear where entered, overlaps resolve by order, every ROI whole |
| G3 ✅ | `.vct.json` import/export (later removed, §5.5) | Round trip; virtual-ct sample imports |
| G4 ✅👁 | Export of the geometric kind through the existing P2/P3 pipeline (CT, SEG, RTSTRUCT on the grid), QC markers, codes, patient defaults | Round trips; opens from the tree |

### X: P9 for all kinds, and the virtual-ct export features

P9 is being implemented for the cranial kind. The X steps start once it has
landed and extend it; they do not redo it. If P9 already covers part of a
step, that part drops out.

| Step | Content | Done when |
|---|---|---|
| X1 ✅ | P9's UIDs, export grid and Source Series Information for the body-region and geometric kinds; export grid **Custom** preset; centred grids for the geometric kind; per-kind FOV | P9's tests run for every kind; centred-grid parity test |
| X2 👁 | HDSS (`render_labels`) with `Own` ROIs; **BRTO and HDSS in one export** | HDSS round trip on the *Overlaps* template; both sets reference the same CT |
| X3 👁 | P9's *Tilted* and *Sheared* for every kind | P9's tests per kind; virtual-ct's tilt cases |
| X4 👁 | Pose / FoR rotation (§7.3), FoR UID takes the pose; REG to the unrotated frame | Pose and REG tests; aligned overlay in the viewer |
| X5 ✅👁 | RT Plan + RT Dose with per-shape dose and `PTV` typing (§7.5); check `rtplan_worker` with a beamless plan first (R3) | Dose round trip; dose and RTSS link in the bundle |
| X6 👁 | Geometric extras: HDSS *parallel to the images* and *object orientation* planes (§7.4), *Pixel edges* contours (§7.6), UID root | Object-orientation round trip; viewer shows a rotated cylinder's contours across its axis |
| X7 | Opt-in reference comparison against virtual-ct (§9) | Runs green on a folder the user exports |

### S: shared groundwork for the body regions (§6.1)

| Step | Content | Done when |
|---|---|---|
| S0 | `anatomy/common.rs` and `anatomy/spine.rs`; the neck ported onto the spine module | Cranial hashes unchanged (G0 test) |
| S1 | `anatomy/lesions.rs`: host-organ placement; `metastases.rs` as the cranial adapter | Plan 60's tests unchanged |
| S2 👁 | `PhantomKind::Thoracic/Pelvic`, `KindTag`, the hooks (§7.7, §8), `CTV` typing, both tab forms, placeholder builders (envelope, spine column, one organ) through preview and export, tissues appended (§6.8); preview times at 1 mm measured (R2) | Whole pipeline works for both kinds |

### T: thoracic kind (timeboxed per phase)

| Phase | Steps in order | Result |
|---|---|---|
| T1 👁 | Envelope with fat and breasts → wall muscles → spine T1–T12 + discs + canal/cord → ribs, costal cartilage, sternum, clavicles, scapulae → `Chestwall_L/R` | Recognisable chest wall and skeleton |
| T2 👁 | Diaphragm domes → lungs → trachea, carina, bronchi → hilar vessels → lung texture → nodules as targets (S1) → liver dome | Lung SBRT fixture: CT, lungs, GTVs, plan and dose |
| T3 👁 | Heart and pericardium → aorta, SVC, pulmonary artery → oesophagus → thyroid, brachial plexus → lower-neck vessels and muscles | Complete mediastinal OAR set |
| T4 | Presets (incl. `emphysema`), `#[ignore]` multi-seed suite, performance pass | |

### P: pelvic kind (timeboxed per phase)

| Phase | Steps in order | Result |
|---|---|---|
| P1 👁 | Envelope with gluteal fat → muscles → bony pelvis (ilium, sacrum with canal and cauda, pubis, ischium, acetabula) → femoral heads and necks → L4–L5 | Recognisable pelvis and hips (R1: timebox) |
| P2 👁 | Bladder from `bladder_fill` → prostate with urethra → seminal vesicles, penile bulb → rectum from `rectum_fill` → sigmoid stump → pelvic fat | Prostate OAR set; the filling presets move the prostate |
| P3 👁 | `CTV_Prost`, `PTV_Prost` as `Own` targets with the dose → plan and dose export → `CTV` typing in the viewer's ROI list | Prostate RT fixture: CT, OARs, CTV/PTV, plan and dose |
| P4 | Presets (incl. the filling pair), `#[ignore]` multi-seed suite, performance pass | |

**Order recommendation.** G0–G4 and X1, X5 are done. S0–S2 first: they
are small, and S2 ends with both kinds selectable. Then T1–T4, then
P1–P4 (the pelvis is the smaller kind and could go first if the prostate
fixture is wanted sooner; the thorax reuses more of the neck, which is why
it is listed first). The remaining X steps (X2–X4, X6, X7) are
independent of S/T/P and fit between phases while manual checks are
pending; X3 waits on plan 62.

### Docs

- `CLAUDE.md`: the phantom crate now has three kinds; `Own` ROIs break
  "one label volume gives every ROI".
- Plan 58: mark P9 as continued here (§7), and §1.2's RT Plan/Dose
  non-goal as revised.
- User documentation in `doc/`: the three kinds, and the virtual-ct import.

---

## 11. Risks

- **R1: the bony pelvis.** Ilium, sacrum, pubis and acetabula are the one
  shape in either kind without a simple analytic stand-in. Timebox P1. The
  fallback is a ring of thick tubes and plates that is closed, encloses
  the femoral heads and has the right HU, without the real contours. (The
  bowel, the first draft's R1, is gone with the abdomen.)
- **R2: render size.** At 1 mm the thorax is about 31 M voxels and the
  pelvis 25 M, three and two and a half times the head (§6.9), with large
  uniform regions (lungs, fat, bladder) where the culling is cheap. Measure
  with the S2 placeholders; if a 1 mm preview passes 30 s, the kinds
  default to the *Quick* internal grid and the `perf` pass (plan 58
  §13.14) moves from T4/P4 to T2/P2. The geometric kind is trivial (a few
  analytic shapes).
- **R8: lung texture.** Two generations of hilar vessels plus noise may
  still look flat next to a real lung. Accepted for v1; a procedural
  branching tree is an extension, not a blocker, since the nodules, the
  OARs and the dose do not depend on it.
- **R3: a dummy RT Plan in the viewer.** `rtplan_worker` filters out
  plans without beams. Check before X5 (§7.5). *Checked in X5:* only the
  MLC tab drops them (nothing to show); the MPR load and the bundle keep
  them (§13.7).
- **R4: sheared stacks in the series loader** (plan 58 §7.4 risk), now also
  needed by virtual-ct's tilt cases. Check first in X3; if it fails, the
  viewer fix is its own plan.
- **R5: `Own` ROIs.** They break plan 58's "one label volume gives every
  ROI". Anything that derives an ROI from labels alone (the HDSS label pass,
  the dose) must go through `roi_masks`/the rule, not through `labels`
  directly. A test renders the *Overlaps* template and checks every
  exporter.
- **R6: recipe compatibility.** The `kind` field changes the JSON layout.
  Old recipes must keep loading and keep their fingerprint (G0 tests).
  Workspaces skip phantom tabs today (plan 58 §13), so nothing there breaks.
- **R7: overlap with P9 in flight.** G0 restructures the recipe and the
  renderer's entry point while P9 changes the export around them. Sequence
  G0 after P9 (§10) instead of in parallel.

---

## 12. Decisions and later work

Decided (2026-10-16):

1. **Abdomen:** no breath-hold variant in v1. The scope still gets a last
   look before A0. *Superseded on 2026-11-15 by decision 7.*
2. **Dose per shape**, default 1 Gy (`ShapeSpec::dose_gy`, §5.1, §7.5).
3. **ROI type:** structures with a dose are `PTV`; inserts without one stay
   `ORGAN`, the body `EXTERNAL` (§7.5).
4. **REG:** a rotated export writes a rigid Spatial Registration to the
   unrotated frame of reference (§7.3).
5. **Grid overlays in the MPR** (virtual-ct's internal and export grid
   lines): later, not in this plan. Useful for seeing where export slices
   cut the reference; a small plan of its own.
6. **Dose in the preview:** later. The exported RTDOSE opens on the CT; an
   in-memory dose overlay in the preview tab would need a dose path without
   DICOM.

Decided (2026-11-15):

7. **No abdomen.** The upper abdomen is replaced by two smaller kinds, a
   thoracic (lower neck and lungs) and a pelvic (prostate and bladder)
   one, §6. Neither has a bowel; the rectum stays as the prostate's OAR.
   Each is a complete RT fixture with targets (lung nodules through the
   host-organ placement; `CTV_Prost`/`PTV_Prost` as `Own` ROIs) and the
   plan and dose export. Shared groundwork first (S0–S2), thorax before
   pelvis unless the prostate fixture is wanted sooner.

Still to settle during implementation:

- ~~The SEG codes for geometric shapes (§7.7), checked against the standard.~~
  Decided in G4 (§13.5).
- Whether the cranial GTVs get a per-lesion dose like the geometric shapes
  (v1: 1 Gy each, §7.5).

### 12.1 The abdominal kind, re-evaluated (2026-11-15)

*The §6.x and A-step references below are to the first draft's abdominal
§6, replaced the same day (see the outcome at the end); §6 now holds the
thoracic and pelvic kinds.*

Decision 1 promised §6 a last look before A0. Phantom work stopped on
2026-10-17 after X5; nothing abdominal exists beyond the disabled *Kind*
button (`KindTag::Abdominal`, `new_recipe` → `None`). This is that look.

**What the code offers it.** The crate plumbing is ready: the SDF toolkit
(tubes, smooth booleans, noise displacement, `Inset` and `Field` layers,
bound grids), the "last sibling is fat" filler, `Phantom`, the renderer,
`roi_masks`, the whole export pipeline and the per-kind hooks in
`model/phantom.rs` (grid layout, window presets, body part, patient
defaults, titles). Adding the kind is anatomy code, not infrastructure.

**What §6 gets wrong or underestimates.**

1. *"Reuse the neck's vertebra builder"* (§6.3) is not available as such.
   `neck.rs` keeps `vertebra`, `arch`, `typical` and the discs private and
   tied to its `Frame`, `spine_y`, `canal_y` and the cervical transverse
   foramina. Lumbar levels need their own table, their own curve and a
   shared `spine` module extracted first. Budget it as new code with the
   neck as the template.
2. *Size.* §6.2 lists about 35 ROIs in seven groups, as many as the whole
   head and neck, which took P4–P7 plus plan 59. The neck alone was 1.5 k
   lines. A1–A4 as written are 4–6 k lines of anatomy code, with the bowel
   (A4, risk R1) the least predictable part.
3. *No targets in v1.* With X5 in place a phantom is RT test data when it
   has something with a dose. §6.1 names liver, kidney and pancreas SBRT
   as the purpose, but v1 has no lesions, so the export's *RT Plan + RT
   Dose* stays disabled and the kind yields a CT with an OAR set, nothing
   a head does not already exercise. Plan 60's placement is brain-bound
   (`metastases::Room` is built from the hull, the posterior fossa and the
   brainstem), but it is a pure function of SDFs, so a `Room` made of a
   host organ plus exclusions (vessels, gallbladder) is a moderate
   generalisation, not a rewrite.
4. *R2 is overstated.* After the P7 performance pass the head previews at
   1 mm in about 6 s. The abdomen's internal grid is roughly 1.7× the
   voxels (R2), so 10–15 s; acceptable. The real cost is culling: uniform balls
   fail in a bowel full of small loops, which argues for the bowel-bag
   fallback (R1) from the start rather than as a retreat.

**Options.**

- *A. §6 as written* (A0–A5): the realistic upper abdomen, 4–6 k lines,
  bowel loops included. Highest realism, longest and least predictable.
- *B. Abdominal OAR phantom with liver targets* (recommended): the same
  pipeline and FOV, a reduced organ list, lesions in the liver in v1.
  - A0 as written.
  - A1: envelope, subcutaneous fat, muscle wall, psoas; lumbar spine T9–L4
    with discs, canal, cord and cauda (new `spine` module shared with the
    neck's arch helper); ribs 10–12 as plain tubes, no costal cartilage.
  - A2: diaphragm and lung bases; liver with gallbladder; spleen; kidneys
    (cortex, medulla, sinus); adrenals. **Plus liver metastases**: a host
    organ `Room` for plan 60's placement, `GTV` ROIs with 1 Gy, so the
    export writes a plan and a dose. This is the first useful fixture
    (liver SBRT: CT, OARs, GTV, plan, dose).
  - A3 (reduced): aorta, IVC, portal vein; stomach with content; pancreas
    as one lobulated body. Duodenum, renal vessels, coeliac and SMA move
    to §6.6.
  - A4 replaced by the R1 fallback: one `Bowel` ROI (TG-263 has it) as a
    bag below the transverse colon level with a fluid / gas / wall texture
    and no explicit loops; the colon frame and small-bowel loops move to
    §6.6.
  - A5 as written.
  About 2.5–3.5 k lines over three phases; the bowel is no longer the
  critical path.
- *C. Drop the kind.* Legitimate if no abdominal fixture is needed: the
  geometric kind covers the known-answer tests and the head the realistic
  workflow. Then remove the *Abdominal* button rather than leave "Not
  available yet" for good, and move §6 to a later-work note.

**Independent of this:** X2, X3, X4, X6 and X7 do not touch the abdomen
and the abdomen does not touch them; X3 waits on plan 62 (sheared stacks
in the viewer). A0 can start whenever the scope is chosen.

**Outcome (same day):** none of A–C. The abdomen is split into a thoracic
and a pelvic kind with no bowel in either (decision 7, §6). What carries
over from option B: the shared spine module, the host-organ lesion
placement, targets in v1, the placeholder-first phase, the R2 estimate.
What goes: liver, kidneys, spleen, pancreas, stomach, the bowel bag, the
retroperitoneal vessels. The first draft's §6 (abdomen) is kept only in
the git history of this file.

---

## 13. What the code does (implementation notes)

### 13.1 G0 (kind-independent phantom)

- **`phantom::Phantom`** (`model.rs`): tree, bounds, seed, warnings,
  lesions. `Anatomy` is a unit builder: `Anatomy::build(&PhantomParams) ->
  Phantom`. The renderer, `render_labels` and `Phantom::roi_masks` take
  `&Phantom`. The pose (§4.1) is not there yet; it comes with X4.
- **`StructureInfo`** gained `roi_rule: RoiRule` (`Subtree` default, `Own`)
  and `hu: Option<f32>`, both `#[serde(default)]`. `Node::own_roi()` /
  `Node::hu()` set them; the tree builder refuses `Own` on anything but a
  top-level node with its own SDF. `Phantom::roi_masks` evaluates `Own`
  from G1 on; in G0 it is the plain subtree rule.
- **Sampler**: a per-label fixed HU bypasses the tissue table and the
  per-voxel tissue cache (a fixed label never enters the cache, so the sum
  order for the head is unchanged). `Kernel::None` (σ 0, `NONE`) and
  `CtParams::supersample` (`Auto` / `Regular(n)`: n³, no jitter) are new;
  `supersample` is not serialised while `Auto`.
- **Recipe**: `PhantomRecipe { name, kind: PhantomKind, grid, ct }`, kind
  externally tagged. Deserialisation goes through `RecipeFile`, which takes
  a legacy `anatomy` as `Cranial`. `fingerprint()` hashes the legacy layout
  for a cranial recipe; `phantom_fingerprint()` (was
  `anatomy_fingerprint`) hashes the kind's parameters, for a head its
  `PhantomParams` as before. `upgrade_model()` is per kind, `model_version()`
  names the model ("anatomy v6") for the form and SoftwareVersions.
- **Tab**: a *Kind* row (Cranial; the others disabled until they exist),
  per-kind recipes stashed while another kind is shown (name shared), the
  cranial form in `ui/phantom_tab/cranial.rs`, a *Partial volume* row
  (Adaptive / Regular n³), kernel *None*. Patient defaults come from the
  recipe (`default_patient_name/id`) and follow kind and seed changes until
  edited.
- Tests: `cranial_renders_are_unchanged` (HU and label hashes at 4 mm for
  seeds 0 and 1, recorded before the refactor),
  `recipes_saved_before_kinds_load_as_cranial` (a recipe saved before G0,
  `src/model/testdata/phantom_recipe_cranial_v1.json`, loads with both
  fingerprints as recorded).

### 13.2 G1 (shapes, geometric phantom, `Own` ROIs)

- **SDF primitives** (`sdf.rs`): `CappedCylinder`, `CappedCone` (Quilez,
  exact; a cone is `r_top = 0`) and `Torus`, all along local `z` and centred
  on the origin, plus `Sdf::frustum(h, bottom, top)` for both pyramids: the
  intersection of the four slanted face planes and the bounding box
  (exact inside, a lower bound outside). The gradient-estimate Lipschitz
  test skips frusta (central differences across the apex creases read
  1.01); `frusta_are_lipschitz_one` checks `|f(a) − f(b)| ≤ |a − b|`
  on point pairs instead.
- **`phantom::geometric`**: `GeometricPhantom { version, body: BodyBox,
  background_hu, shapes: Vec<ShapeSpec> }`, `ShapeSpec` and `ShapeKind` as
  §5.1 (`GEOMETRY_VERSION` 1). `build()` puts the visible, valid shapes as
  top-level nodes in reverse list order before the body box, each
  `own_roi()` with its fixed HU; the body is keyed `external` (so the
  exporters type it `EXTERNAL`), the shapes `shape_<list index>`.
  `StructureTree::renumbered(keys)` then numbers body, shape 0 … n−1.
  Rotations are orthonormalised (Gram–Schmidt) with a warning when off by
  more than 1e-6 or mirrored. `background_hu` becomes the label-0 value
  through `Phantom::with_background_hu`.
- **`Own` masks**: `Phantom::roi_masks` runs the subtree rule for the rest
  and evaluates each `Own` structure's own SDF
  (`StructureTree::own_shape`, the same clamped value and sign `label_at`
  uses) at the voxel centres in its box, computed by `Grid::center_f32`
  exactly as the renderer does, then crops.
- Tests (`geometric::tests`): `shapes_match_virtual_ct` (every kind, three
  random poses, 20 000 points against the transcribed `inside_local`),
  `overlaps_resolve_by_list_order_and_rois_stay_whole`,
  `materials_render_at_their_values`,
  `partial_volume_matches_the_analytic_volume` (sphere within 0.5 %, a
  voxel-aligned cube without partial voxels), `a_torus_has_its_volume_and_its_hole`
  (virtual-ct's `test_torus`), rotation and serde round trips.

### 13.3 G2 (geometric section, templates, preview)

- `PhantomKind::Geometric(GeometricPhantom)`. A new geometric recipe
  (`PhantomRecipe::geometric`) has kernel *None*, noise 0 and
  `Regular(4)`. Its fingerprint hashes the whole recipe without the name;
  `seed()` is 0; `model_version()` "geometry v1".
- Naming: `title()` "Geometric <name>" / "Geometric phantom",
  `tab_label()` the same; cranial unchanged ("Phantom 7"). Patient defaults
  `PHANTOM^<NAME>` (upper case, `_` for spaces) or `PHANTOM^GEOMETRIC`, ID
  `PH-<phantom fingerprint>`. The tab now lets both follow every recipe
  change (seed, kind, shape edits, load) for as long as they are at their
  defaults (`follow_patient_defaults`).
- `PhantomRecipe::window()` (brain 40/80, or `window_for_materials`) and
  `initially_visible()` (all ROIs for geometric) drive the preview;
  `to_structures` takes the visibility as a predicate.
- Crate: `geometric::Template` (*Empty body*, *One of each*, *Overlaps*,
  *Thin and small*), `window_for_materials` (virtual-ct's), and
  `GeometricPhantom::warnings()` so the form shows them without building.
- Form (`ui/phantom_tab/geometric.rs`): template combo + *Use* (replaces
  the shapes, keeps the body), body grid (name, size, HU, colour,
  background HU), shape table (shown, swatch, name, kind, HU, summary) with
  *Add ▾*, *Duplicate*, *Delete*, *Up*, *Down*, and the editor for the
  selected row (kind change keeps centre, HU and rotation; dose; turn by n°
  about X / Y / Z, *Reset*, the matrix read-only). List changes are
  deferred until the table closure returns; rows are keyed by a serial per
  shape.
- The internal grid is still `Grid::iso` from the bounds' minimum; the
  centred grid comes with X1.

Manual check (👁):

1. *Tools → Generate Phantom…*, *Kind: Geometric*. The form shows
   *Template*, *Body* and one sphere. Kernel *None*, noise off, *Partial
   volume: Regular n = 4³*.
2. *Preview*: a tab "Geometric phantom", window about 50/220; the body and
   the sphere as ROIs, both visible; the sphere in the centre.
3. *Template: Overlaps → Use*, *Preview*. Where cuboid and sphere overlap
   the cuboid's value shows; the sphere's ROI is a whole ball (contour in
   the cuboid), the cylinder's ROI is whole inside the torus.
4. Add a cone, set its centre to (50, 50, 0), turn it 90° about X: its
   apex points along −y (anterior; +90° about X turns local +z to −y).
   Move it up and down the list; the preview follows the order.
5. Switch to *Cranial* and back: both forms keep their edits; the patient
   name follows the kind unless edited.

### 13.4 G3 (`.vct.json`; removed since, see §5.5)

- `model/vct_project.rs`: `import(text) -> VctProject { recipe, patient }`
  and `export(recipe, patient) -> (text, warnings)`. `is_vct_project`
  tells a project (top-level `shapes` array) from a recipe, so one button,
  *Load recipe or virtual-ct project…*, takes both. *Export virtual-ct
  project…* appears for a geometric recipe.
- Mapping: `PhantomBody` → `body` (wherever it is in the list), every
  other entry → a shape in order (dose 1 Gy, virtual-ct's), `spacing` →
  internal grid `GridPreset::Custom { xy_mm, z_mm }` (new, §7.2; the form
  has a *Custom* entry with both spacings), `patient` → the export's
  name, ID and sex, `windowing` → `GeometricPhantom::window`. Background is
  −1000 HU. The export writes the body first, leaves ellipsoids out and
  warns about them, about doses other than 1 Gy and about a background
  other than air.
- `GeometricPhantom::window: Option<[f64; 2]>` (form: *Window — from the
  materials* or C/W). It is left out of `phantom_fingerprint()`, so
  changing the window never moves study, frame of reference or default
  patient ID.
- `PhantomExportSettings::patient_sex` (form: none/M/F/O), default from
  the recipe (empty for a head, `O` for a geometric phantom), written as
  PatientSex. It follows the recipe like name and ID.
- `GridPreset::spacing_mm` became `pixel_mm`/`slice_mm`; `spacing_label`
  names the internal grid in the export form.
- Tests: `a_project_saved_by_virtual_ct_imports` (a project as
  `save_project` writes it, with an unknown field),
  `unknown_types_and_missing_fields_are_named`,
  `import_export_import_is_identity` (exact for that project; the *One of
  each* template within 1e-9, since serde_json's default float parser is
  not exact to the last bit), `custom_internal_grids_cover_the_phantom`.

### 13.5 G4 (export of the geometric kind)

- The existing pipeline (CT, SEG, BRTO/HDSS) takes a geometric recipe as
  is; ROIs come from `Phantom::roi_masks`, so the `Own` shapes are whole.
- **Header per kind** (`PhantomRecipe`): `study_kind()` ("Geometric
  phantom" when unnamed), `window_presets()` (geometric: one window from
  the materials or the fixed one, explanation `PHANTOM`; head: BRAIN and
  BONE as before), `body_part()` (none for geometric: CID 4031 has no
  term and virtual-ct writes none), `is_qc_subject()`: a geometric export
  writes `QualityControlSubject YES` (0010,0200) and `ContentQualification
  RESEARCH` (0018,9004) in every instance. ImageComments read "Synthetic
  geometric phantom, recipe …". Series descriptions come from `title()`:
  `Geometric <name> CT 2 mm …`.
- **Codes** (§7.7, decided): SEG segments of a geometric phantom are
  category SCT 260787004 "Physical object" (CID 7150) with type SCT
  706342009 "Phantom". CID 7193 → CID 7157 has no phantom; 706342009 is
  DICOM's own code for one (CID 4052 "Dose Phantom Devices", CP-2425) and
  CID 7193 is extensible. RT ROI Observations carry the same, except the
  body (`external`), which stays the External Body Model. RT ROI
  Interpreted Type: body `EXTERNAL`, inserts `ORGAN` (the `PTV` typing of
  shapes with a dose comes with X5).
- Test: `a_geometric_export_round_trips` (*Overlaps* at 4 mm: CT through
  the folder backend with the materials' window, QA markers, patient
  `PHANTOM^GEOMETRIC` / sex `O`, no body part, kernel `NONE`; SEG codes and
  whole masks; BRTO per voxel; a head has no QA markers).
- Noted, not changed: the anatomical category the head uses,
  SCT 123037004, is listed as 91723000 "Anatomical Structure" in the
  current CID 7150.

Manual check (👁):

1. Geometric, *Template: Overlaps → Use*, *Export DICOM*, internal grid,
   SEG and RT Structure Set ticked, to the folder connection.
2. The tree shows patient `PHANTOM^GEOMETRIC`, study "Geometric phantom",
   series `Geometric phantom CT 1 mm`, `… SEG 1 mm`, `… RTSS BRTO 1 mm`.
3. The CT opens with the materials' window. The RTSTRUCT's sphere is a
   whole ball, crossing into the cuboid. Attributes of a CT slice:
   QualityControlSubject YES, ContentQualification RESEARCH, no
   BodyPartExamined, PatientSex O.

### 13.6 X1 (grids per kind, *Custom* export grid)

- Most of X1 was already in place after G4. P9's UIDs (study and frame of
  reference from `phantom_fingerprint()` + patient ID) and the Source Series
  Information Sequence go through the shared pipeline, so they hold for the
  geometric kind as built. X1 adds the per-kind grid layout and the *Custom*
  export grid. The body-region kinds do not exist yet; S2 gives each an
  `Anchored` layout with its field of view.
- **`GridLayout`** (`model/phantom.rs`), from `PhantomRecipe::grid_layout()`:
  - `Anchored { fov_mm }`: plan 58's scheme for the anatomical kinds. The
    internal grid starts at the bounds' minimum; an export stack starts on
    its first plane and is centred in-plane on the bounds. Head: 250 mm.
  - `Centred`: the geometric kind. Every grid is centred on patient
    (0, 0, 0), the body centre. The internal grid has an odd count on each
    axis (`centred_count`), so a voxel centre lies there; it covers
    `max(|min|, |max|)` of the bounds per axis. A 512² preset has the
    internal pixel spacing (field of view 512 × pixel, virtual-ct's).
    *Tilted*/*Sheared* turn about (0, 0, 0) instead of the bounds' centre.
- **Parity on the export side.** `aligned_slice_count(n, slice, internal)`
  is virtual-ct's rule with the roles swapped: when the slice spacing is an
  odd multiple of the internal spacing, an even count would put every slice
  centre halfway between planes, so it goes up by one. With an even
  multiple, either parity works and `n` stays. Unaligned spacings are left
  alone (the form warns as before). Consequence for X7: virtual-ct's own
  even-count CTs (512 mm at 1 mm, say) come out here with one more slice,
  shifted by half a slice. The reference comparison has to use settings
  where both agree (an odd count, or an even multiple), or match slices by
  position.
- **`ExportGrid::Custom { pixel_mm, slice_mm, length_mm }`**: 512², slice
  spacing = thickness, `round(length / slice)` slices (at least one),
  placed by the layout. It is no longer `Eq` (f64). `label()` now returns a
  `String`. Tilted and sheared stacks ignore the length and cover the
  phantom, as the presets do.
- **Call sites**: `PhantomRecipe::internal_grid(bounds)` (preview worker)
  and `PhantomRecipe::grids(settings, bounds)` (export, the form) replace
  `recipe.grid.grid(…)` and the export's `grids_of`.
- **Form**: *Image grid* has a *Custom* entry with *pixel*, *slice* and
  *length*. Picking it starts from the grid in use. The tooltip names the
  kind's field of view. The line under the export section now shows the
  export grid's size (voxels, spacing, extent), cached per recipe
  fingerprint and export grid.
- Tests: `grid_presets_cover_the_phantom` and
  `export_slices_lie_on_internal_planes_when_aligned` run for both kinds and
  include custom grids with odd and even counts;
  `geometric_grids_are_centred_on_the_body` (virtual-ct's
  `test_geometry_alignment` and `test_grid_alignment`: internal and export
  grids centred on (0, 0, 0), both parities reached, the parity rule);
  `the_field_of_view_is_the_kinds`; `custom_export_grids_have_their_values`;
  the UID test has a geometric block (study and frame of reference shared
  across export grids and windows, another phantom gives another study);
  `a_geometric_export_round_trips` now renders on the centred internal grid
  and checks the Source Series Information.

Manual check:

1. *Kind: Geometric*, *Preview*. The sphere sits exactly in the middle of
   the volume in all three views (the grid is centred on it).
2. *Export DICOM → Image grid: 512² × 5 mm*: the line below the export
   section shows `512 × 512 × N voxels of 1 × 1 × 5 mm` with N odd and the
   extent covering the 150 mm body. Switching the internal grid to *Quick*
   makes it 2 × 2 × 5 mm.
3. *Image grid: Custom*: *pixel*, *slice* and *length* appear, starting
   from the previous grid. Set 0.5 / 3 / 150 on the 1 mm internal grid: the
   line shows 51 slices (50 rounded up to an odd count) and no warning. Set
   slice 2.5: the ⚠ warning appears.
4. Export with *Custom* to the folder connection: the CT has 512² slices at
   the custom spacing, and the SEG/RTSTRUCT overlay it.
5. *Kind: Cranial*: the tooltip says 250 mm; *Custom* works there too, its
   first slice on the internal grid's first plane.

### 13.7 X5 (RT Plan and RT Dose)

Built ahead of X2 and X4, so an export has one structure set and no pose:
one plan + dose pair, referencing the one RT Structure Set (BRTO or HDSS).
With X2's two sets, the pair is to be written per set; with X4's pose, the
dose grid has to cover the posed phantom.

- **R3 resolved, no viewer change.** `parse_rtplan` keeps a plan without
  beams (a debug log only); `load_rtplan_into_mpr` and the DVH pane's
  prescriptions get it. Only the MLC tab filters beamless plans, correctly.
  The RT bundle links plan → structure set and dose → plan by UID, beams
  play no part; `num_tx_beams` is `None` without a fraction group, so the
  overview shows no count.
- **Doses.** `StructureInfo::dose_gy` (crate, `#[serde(default)]`), set by
  `Node::dose` (≤ 0: none); the geometric build passes each shape's
  `dose_gy`. `model::phantom::target_dose_gy` is the rule the exporters use:
  an ROI's own dose, or 1 Gy for a plan-60 GTV, never the body, capped at
  `MAX_DOSE_GY` 65. `interpreted_type`: `EXTERNAL`, `GTV` (metastases), `PTV`
  (a dose), `ORGAN`; the preview ROIs follow it too.
- **`PhantomRecipe::has_targets()`** decides the form's checkbox without
  building (a visible valid shape with a dose; metastases mode with a
  count or a list). `run_export` checks the built phantom again
  (`rtplan::targets`), and writes the pair only with the RT Structure Set
  as well, warning otherwise.
- **`PhantomExportSettings::include_rt_dose`** (default off). Form: *Also
  write → RT Plan + RT Dose*, disabled without a target or without the RT
  Structure Set, with a tooltip saying which.
- **`phantom_export/rtplan.rs`**: series 4, `RTPLAN.dcm`, label
  `PHANTOM_PLAN`, name = the series description (`… RTPLAN 1 mm`),
  Frame of Reference, geometry `PATIENT`, Referenced Structure Set, one Dose
  Reference per target in structure order (`VOLUME`, `TARGET`, purpose
  `QA`, interpretation `ACTUAL`, description = ROI name, Referenced ROI
  Number = structure id, Target Prescription Dose to the mGy). No beams, no
  fraction group, no Plan Intent (virtual-ct writes none).
- **`phantom_export/rtdose.rs`**: series 5, `RTDOSE.dcm`, the **internal
  grid** as is (always axial; frames on its planes, so on every CT slice
  centre of an aligned export), u16, `DoseGridScaling 0.001`, `GY` /
  `PHYSICAL` / `PLAN`, relative Grid Frame Offset Vector, Frame Increment
  Pointer, Referenced RT Plan, Dose Comment = series description.
  `dose_pixels` paints the targets' ROI masks on the internal labels in
  structure order (a later target overwrites; a structure without a dose
  paints nothing). `Own` shapes come whole from `roi_masks`, so the label
  order decides only where targets overlap, as §7.5 asks. The internal
  labels are rendered once for HDSS and dose together.
- UIDs: `rtplan_series/sop`, `rtdose_series/sop` from the series key;
  Dose Reference UIDs `other("dose-reference-<id>")`.
- `dose_worker::decode_dose_object` is the decoder split from the retrieval,
  so tests decode an object; `rtplan_worker::parse_rtplan` /
  `parse_dose_reference_overview` and the bundle's `plan_info` /
  `rtstruct_info` / `dose_info` are visible to tests in `app`.
- Tests: `rt_plan_and_dose_round_trip` (*Overlaps* with 2 / 0.5 / 0 / 1 Gy:
  ROI types; the plan parses without beams, references and doses; the dose
  through the viewer's decoder on the internal grid, every voxel equal to
  the last target's dose by `roi_contains`, spot checks where sphere and
  cuboid overlap; frames on a 12 mm export's slice centres; one complete
  RT bundle), `plan_and_dose_are_written_only_with_targets` (`run_export`
  to a folder: geometric writes RTPLAN + RTDOSE, a head without
  metastases neither), `the_last_target_wins_and_doseless_structures_paint_nothing`,
  `shapes_carry_their_dose` (crate); `lesions_export_as_targets` checks the
  GTVs' 1 Gy; G4's round trip now expects `PTV` for the inserts.

Manual check (👁):

1. *Kind: Geometric*, *Template: Overlaps → Use*. In the editor give the
   sphere 2 Gy, the cuboid 0.5 Gy, the cylinder 0 Gy.
2. *Export DICOM*: *RT Plan + RT Dose* is enabled; untick *RT Structure
   Set* and it greys out (tooltip: needs the structure set). Tick both,
   BRTO, export to the folder connection.
3. The tree shows `… RTPLAN 1 mm` (series 4) and `… RTDOSE 1 mm` (series
   5) next to CT and RTSS. The RT bundle overview lists one bundle with
   plan `PHANTOM_PLAN`, the structure set and the dose, no beam count.
4. Open the bundle: the CT with the RTSS and the dose wash. Sphere 2 Gy,
   cuboid 0.5 Gy (also where it covers the sphere), cylinder no dose,
   torus 1 Gy. The ROI list types the sphere, cuboid and torus as PTV, the
   cylinder ORGAN.
5. DVH pane: each PTV a step at its dose; the prescriptions (2 / 0.5 / 1
   Gy) show for the targets. The plan's dose-reference viewer lists three
   targets.
6. *Kind: Cranial* without metastases: the checkbox is disabled (tooltip:
   no target). With two defined metastases it is enabled; the export's
   dose is 1 Gy in both GTVs, which stay typed GTV.
