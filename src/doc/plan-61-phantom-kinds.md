# Plan 61 — Phantom kinds: cranial, abdominal, geometric

Status: **proposed**; the open points of the first draft are decided (§12).
Plan 58's P9 is being implemented in parallel; the X steps (§10) build on
it. Extends `plan-58-procedural-phantom.md` (the cranial
phantom, its renderer, export and §7.4 / P9). Brings in the Python tool
**virtual-ct** (`/mnt/data/dev/forgejo/virtual-ct`, "Virtual Phantom CT
Generator", IHE-RO open source tooling) as a third kind of phantom, and
defines a new abdominal phantom.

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
| **Abdominal** | a procedural upper abdomen, built like the head | new, defined here (§6) |
| **Geometric** | a box "body" with geometric inserts (sphere, cuboid, cylinder, cone, frustum, pyramid, truncated pyramid, torus), each with its own HU | ported from virtual-ct (§5) |

All three share the renderer, the preview tab, the recipe and the DICOM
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
- Abdomen: no contrast phases, no breath-hold variants, no breathing motion
  or 4D CT, no pelvis, no lesions in v1 (extension points in §6.6).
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
| `.vct.json` | import into a geometric recipe; export back (§5.5) | |
| root UID field | optional UID root in the export settings (§7.7) | |

---

## 3. Layout

The crate stays one crate with no GUI and no DICOM (CLAUDE.md rule). It gains
two modules and makes the head one kind among others:

```
crates/phantom/src/
  model.rs        Phantom: built tree + bounds + seed + pose + warnings (§4.1)
  anatomy/        unchanged content: the head (PhantomParams, head.rs, brain.rs, …)
  abdomen/        mod.rs (AbdomenParams, build), wall.rs, spine.rs, organs.rs,
                  bowel.rs, vessels.rs (§6)
  geometric.rs    GeometricPhantom, ShapeSpec, ShapeKind → tree (§5)
  sdf.rs          + Torus, CappedCylinder, CappedCone primitives (§5.2)
  tissue.rs       + abdominal tissues, appended (§6.4)
src/model/phantom.rs        PhantomRecipe gets PhantomKind (§4.2)
src/model/vct_project.rs    .vct.json import/export (§5.5)
src/ui/phantom_tab.rs       kind selector; per-kind sections move to
src/ui/phantom_tab/{cranial,abdominal,geometric}.rs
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
  `abdomen::build(&AbdomenParams) -> Phantom`,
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
    Abdominal(AbdomenParams),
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
  `ABDOMEN_VERSION`, `GEOMETRY_VERSION`. The upgrade notice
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

### 5.5 `.vct.json`

- **Import** (`model/vct_project.rs`, serde_json): shapes as above,
  `PhantomBody` → `body`, `spacing.xy` / `spacing.z` → an internal grid
  *Custom* spacing (§7.2), `patient` → patient name, ID and sex for the
  export, `windowing` → the preview and export window. Unknown shape types
  fail with a message naming the type. Unknown fields are ignored.
- **Export** as `.vct.json` (Ellipsoid is left out with a warning, since
  virtual-ct does not know it), so a phantom can be checked in the Python
  tool as well.
- The app's own recipe JSON stays the primary format. The import lives
  next to the recipe load button ("Load recipe or virtual-ct project…").

---

## 6. The abdominal phantom (to be defined: proposal)

### 6.1 Scope

An adult upper abdomen for RT test data: liver, kidney and pancreas SBRT,
abdominal OAR sets.

- Field of view: from just above the right diaphragm dome (lung bases
  included) to the iliac crests, about **T9 to L4** (≈ 230 mm). Configurable
  like the head's `fov_inferior_mm`: `fov_superior_mm`, `fov_inferior_mm`.
- Supine, head first. **Origin: the centre of the L1 vertebral body**
  (x = 0 midline, z = 0 mid-height of L1). L1 is in every upper-abdominal
  scan and sits between the liver dome and the kidneys' lower poles.
- Non-contrast CT (the same rule as the head). Contrast phases come with the
  contrast plan that plan 58 §10 lists.

### 6.2 Structures

Built outside in, by plan 58's rule (a child is shaped from its parent).
TG-263 names where they exist (to be verified one by one, as for the head):

| Group | ROIs | Modelling layers (no ROI) |
|---|---|---|
| Envelope | `External` | skin, subcutaneous fat, visceral fat (the default filler, like `neck_fat`) |
| Body wall | `Musc_Psoas_L/R` | rectus, obliques/transversus as one layer, erector spinae, quadratus lumborum, diaphragm (crura included) |
| Skeleton | `Vertebra_T9` … `Vertebra_L4` (only levels in the FOV, as the neck does), `Ribs_L/R` (ribs 9–12 as curved tubes with costal cartilage) | cortex/marrow, discs |
| Canal | `SpinalCanal`, `SpinalCord` (ending in the conus at L1–L2), `CaudaEquina` | CSF |
| Thorax base | `Lung_L`, `Lung_R` (bases only), `Heart` only if the FOV reaches it | pleura |
| Upper GI | `Stomach` (wall + content), `Duodenum`, `Bowel_Small`, `Colon` (ascending, transverse, descending) | content: fluid, gas, faeces |
| Solid organs | `Liver`, `Gallbladder`, `Spleen`, `Pancreas`, `Kidney_L/R`, `Glnd_Adrenal_L/R` | renal cortex, medulla, sinus fat, pelvis (fluid) |
| Vessels | `A_Aorta`, `V_Venacava_I`, `V_Portal`, `A_Renal_L/R`, `V_Renal_L/R`, `A_Celiac`, `A_Mesenteric_S` | |

`Kidney_L/R` include the renal pelvis (subtree ROI); `Stomach` includes its
content, as `Larynx` includes its airway in the neck.

### 6.3 Shapes, briefly

- **Envelope:** a superellipse cross-section that varies along z (wider at
  the flanks, flatter at the back), with the subcutaneous fat as an inset of
  the skin (`Node::inset`) and the muscle wall as a `Layer` field under the
  fat (as the neck's extensors).
- **Spine:** reuse the neck's vertebra builder with lumbar proportions
  (larger bodies, thick pedicles, transverse processes, no foramina). The
  lordosis is a parameter. Ribs are swept tubes (`Sdf::tube`) from the
  costovertebral joints, curving round to the costal margin.
- **Liver:** a deformed ellipsoid stack (right lobe, left lobe, caudate)
  with a smooth union, cut by the gallbladder fossa and the porta hepatis.
  The right dome follows the diaphragm.
- **Kidneys:** bean = ellipsoid minus the hilum, tilted (upper poles medial
  and posterior), the right lower than the left by a parameter. Cortex,
  medulla (pyramids as noise-modulated inner layer) and sinus fat.
- **Bowel:** the hardest part (risk R1). The colon frame is a swept tube
  with haustra (a periodic radius modulation). The small bowel is a set of
  seeded random-walk tubes packed into a "bowel bag" region below the
  transverse colon, with a cap on segment count. Content is drawn per
  segment: fluid, gas or mixed (a noise threshold gives air–fluid
  levels on the dependent side, which is posterior when supine).
- **Vessels:** swept tubes along fixed paths with seeded variation, the aorta
  to the left of the midline in front of the spine, the IVC to the right.

### 6.4 Tissues (appended to `Tissue`)

| Tissue | HU (non-contrast) | Texture |
|---|---|---|
| `Liver` | 60 | low |
| `Spleen` | 48 | low |
| `KidneyCortex` / `KidneyMedulla` | 35 / 28 | none |
| `Pancreas` | 40 | lobulated (fat interdigitation by noise) |
| `Bile` | 8 | none |
| `BowelWall` | 40 | none |
| `BowelFluid` | 15 | none |
| `Faeces` | mixed −400 … 50 | coarse noise with gas bubbles |
| `Lung` | −850 | vessel-like noise |
| `Urine` | 5 | none (renal pelvis) |

Existing: `Fat`, `Muscle`, `Blood`, `CancellousBone`, `CorticalBone`,
`Disc`, `Csf`, `SoftTissue`, `Air`.

### 6.5 Parameters (`AbdomenParams`)

`seed`, `version`, `sex` (written as PatientSex; it moves nothing in this
FOV), `width_mm` (LR, 280–360), `depth_mm` (AP, 190–260),
`subcutaneous_fat_mm` (8–40), `visceral_fat` (0–1: how much fat fills
between the organs), `liver_scale`, `spleen_scale`, `kidney_scale`,
`right_kidney_drop_mm` (0–25), `stomach_fill` (empty / fluid / gas),
`bowel_gas` (0–1), `fov_superior_mm`, `fov_inferior_mm`.

Presets: `adult_male`, `adult_female`, `slim`, `obese`.

### 6.6 Extension points

- Liver metastases through plan 60's lesion machinery (`GTV` ROIs, the
  `target` flag). Plan 60's placement code is brain-specific; it would need
  a "host organ" parameter.
- Contrast phases (arterial, portal venous) as a `CtParams` setting that
  overrides vessel and organ HUs.
- Pelvis (bladder, rectum, prostate/uterus, femoral heads) as its own kind
  or as an FOV extension.
- Breath-hold variants (not in v1): a `breath_hold` parameter
  (inspiration / expiration) that moves the diaphragm and the liver, spleen
  and kidneys about 20 mm in z. Two exports of one seed would then be a
  deformable-registration fixture. Keep the organ placement driven by one
  diaphragm level from A2 on, so this can be added without reshaping
  everything.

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
  *Custom* (xy and z spacing), needed for `.vct.json` imports, which carry
  their own internal spacing. For the geometric kind the internal grid is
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
  mm, abdomen 400 or 450 mm from the habitus, geometric 512 × pixel), plus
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
  value in v1). Abdominal: none in v1. With no targets, the checkbox is
  disabled with a tooltip.
- **ROI type.** A target is typed `PTV` (`RTROIInterpretedType`), an insert
  with no dose `ORGAN`, the body `EXTERNAL`. This departs from virtual-ct
  (`ORGAN` for every insert): a structure the RT Plan prescribes to is a
  target, and a TPS should see it as one. The plan-60 GTVs keep `GTV`.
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
  `PH-<fingerprint>`, sex `O`, or the values from an imported `.vct.json`.
  Window: from the materials (`window_for_materials`: centred on the HU
  range of body and inserts, width range × 1.2 + 100).
  `Manufacturer IHERO`, model `Phantom`, as for the other kinds.
- **Abdominal kind**: `PHANTOM^ABDOMEN_<seed>`, `PA-<seed>`, sex from the
  params; windows ABDOMEN 40/400, LIVER 60/160, BONE, LUNG.
- **Cranial**: unchanged. Plan 58 open point 1 stays open for the
  anatomical kinds.
- **UID root** (export settings, optional, all kinds): when set, UIDs are
  `<root>.<decimal of the hash>`, cut to 64 characters; otherwise `2.25.`
  as now. The derivation (hash of fingerprint, salt, role, index) does not
  change, so determinism holds.
- Series descriptions name the kind: `Geometric <name> CT 2 mm tilt 15°`,
  `Abdomen seed 3 RTSS HDSS 1 mm`.
- SEG codes for geometric shapes: category "Physical object" and a generic
  type for a phantom insert. Pick them from CID 7150/7157 and check the
  values against the standard before use (as plan 58 §13.15 says for the
  vertebrae). RTSTRUCT: no RT ROI Identification Code for shapes;
  `RTROIInterpretedType` as in §7.5 (`EXTERNAL` body, `PTV` shapes with
  dose, `ORGAN` the rest).

---

## 8. The tab

- At the top, a **Kind** selector (three selectable labels: *Cranial*,
  *Abdominal*, *Geometric*). The tab keeps one state per kind, so switching
  back and forth loses no edits. The recipe's name field stays shared.
- Below it, per kind:
  - *Cranial*: today's form, unchanged.
  - *Abdominal*: seed + 🎲, preset, parameter grid (§6.5), as the cranial
    one.
  - *Geometric*:
    - Template combo, *Import virtual-ct project…*, *Export virtual-ct
      project…*.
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
  abdominal → *Standard*, noise 8 HU (a larger body is noisier).
- Preview tab label: `Phantom <seed>` (cranial, as now), `Abdomen <seed>`,
  `Geometric <name>`. Initially visible ROIs: cranial as now; abdominal
  `External`, `Liver`, `Kidney_L/R`, `SpinalCord`; geometric all.
- Preview window: brain 40/80, abdomen 40/400, geometric from the materials.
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
- **`.vct.json`**: import → export → import is identity; a project saved by
  virtual-ct (a small JSON written into the test as a string) imports.
- **Reference comparison against virtual-ct (opt-in)**: with `VCT_REFERENCE_DIR`
  set to a folder exported by virtual-ct from a `.vct.json` in the same
  folder, import the project, export with the same settings and compare:
  CT geometry exactly, HU within 2 (partial-volume order, §4.4), every
  BRTO/HDSS contour within ½ pixel, dose voxels exactly. No-op when unset.
- **Abdomen**: like plan 58's head: landmarks, closed shells (ribs, vertebrae),
  organ volume ranges for 2–3 seeds at 4 mm (liver 1.2–2.0 L, spleen
  0.1–0.4 L, kidney 0.1–0.2 L each), `#[ignore]` 20-seed run.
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
| G3 ✅ | `.vct.json` import/export | Round trip; virtual-ct sample imports |
| G4 ✅👁 | Export of the geometric kind through the existing P2/P3 pipeline (CT, SEG, RTSTRUCT on the grid), QC markers, codes, patient defaults | Round trips; opens from the tree |

### X: P9 for all kinds, and the virtual-ct export features

P9 is being implemented for the cranial kind. The X steps start once it has
landed and extend it; they do not redo it. If P9 already covers part of a
step, that part drops out.

| Step | Content | Done when |
|---|---|---|
| X1 ✅ | P9's UIDs, export grid and Source Series Information for the abdominal and geometric kinds; export grid **Custom** preset; centred grids for the geometric kind; per-kind FOV | P9's tests run for every kind; centred-grid parity test |
| X2 👁 | HDSS (`render_labels`) with `Own` ROIs; **BRTO and HDSS in one export** | HDSS round trip on the *Overlaps* template; both sets reference the same CT |
| X3 👁 | P9's *Tilted* and *Sheared* for every kind | P9's tests per kind; virtual-ct's tilt cases |
| X4 👁 | Pose / FoR rotation (§7.3), FoR UID takes the pose; REG to the unrotated frame | Pose and REG tests; aligned overlay in the viewer |
| X5 ✅👁 | RT Plan + RT Dose with per-shape dose and `PTV` typing (§7.5); check `rtplan_worker` with a beamless plan first (R3) | Dose round trip; dose and RTSS link in the bundle |
| X6 👁 | Geometric extras: HDSS *parallel to the images* and *object orientation* planes (§7.4), *Pixel edges* contours (§7.6), UID root | Object-orientation round trip; viewer shows a rotated cylinder's contours across its axis |
| X7 | Opt-in reference comparison against virtual-ct (§9) | Runs green on a folder the user exports |

### A: abdominal kind (open-ended, timeboxed per phase)

| Phase | Steps in order | Result |
|---|---|---|
| A0 👁 | Placeholder abdomen (envelope, fat, one vertebra column, liver and kidney ellipsoids) through preview and export, `AbdomenParams` skeleton, tissues appended | Whole pipeline works for the kind |
| A1 👁 | Envelope, subcutaneous fat, muscle wall, psoas → spine T9–L4 + discs + canal/cord/cauda → ribs 9–12 | Recognisable body wall and skeleton |
| A2 👁 | Diaphragm and lung bases → liver, gallbladder → spleen → kidneys (cortex, medulla, sinus) + adrenals | Upper abdomen solid organs, OAR set |
| A3 👁 | Aorta, IVC, renal vessels, coeliac/SMA, portal vein → pancreas, duodenum → stomach with content | Retroperitoneum and upper GI |
| A4 👁 | Colon frame with haustra → small-bowel loops in the bowel bag → content (gas/fluid/faeces) → visceral fat as filler | Complete FOV (R1: timebox) |
| A5 | Presets, `#[ignore]` multi-seed suite, performance pass | |

**Order recommendation.** G0 first, but only after P9 has merged: both
touch `model/phantom.rs`, the export settings and the tab (R7). Then G1–G4: the geometric kind
is fully specified by virtual-ct and quick to finish. Then X1–X7, which take
P9 to every kind and add virtual-ct's export features. A0 can run any
time after G0. A1–A5 are open-ended and come last, or in parallel
when export work is waiting on manual checks.

### Docs

- `CLAUDE.md`: the phantom crate now has three kinds; `Own` ROIs break
  "one label volume gives every ROI".
- Plan 58: mark P9 as continued here (§7), and §1.2's RT Plan/Dose
  non-goal as revised.
- User documentation in `doc/`: the three kinds, and the virtual-ct import.

---

## 11. Risks

- **R1: abdominal realism, the bowel above all.** Random-walk tubes can look
  like spaghetti. Timebox A4. The fallback is a bowel bag with a texture of
  fluid, gas and wall, without explicit loops.
- **R2: performance of the abdomen.** A 1 mm preview is about 360 × 260 ×
  240 ≈ 22 M voxels, 1.7× the head, with many boundaries in the bowel.
  Budget a `perf` pass (plan 58 §13.14) in A5. The geometric kind is
  trivial (a few analytic shapes).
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

1. **Abdomen:** no breath-hold variant in v1 (moved to §6.6). The scope in
   §6.1–6.2 (T9–L4 with lung bases, origin at L1, the ROI list) still gets
   a last look before A0.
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

Still to settle during implementation:

- The SEG codes for geometric shapes (§7.7), checked against the standard.
- Whether the cranial GTVs get a per-lesion dose like the geometric shapes
  (v1: 1 Gy each, §7.5).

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

### 13.4 G3 (`.vct.json`)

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
  export grid. The abdominal kind does not exist yet; A0 gives it an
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
