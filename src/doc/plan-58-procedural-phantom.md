# Plan 58 — Procedural head phantom (synthetic CT, later MR)

Status: **P0–P6 implemented** (see §13 for where the code departs from the text). Replaces the stand-alone "image-data-generator" plan
(three `phantom-*` crates, NRRD output, 3D Slicer for inspection). The
generator is built **inside this repository**. The MPR viewer, the structure
display, the DICOM writer paths and the backends it needs already exist here.

See also: `plan-57-defacing.md` (the phantom's face is a fixture for it),
`plan-38-mr-surface-extraction.md` (MR envelope, later MR phantom),
`plan-48-contour-xor-holes.md` (hole convention for RTSTRUCT export),
`plan-11-roi-source-grouping.md` (grouping ~100 ROIs in the ROI table),
`plan-54-stable-viewer-tab-ids.md` (how the worker addresses its tab),
`plan-59-phantom-cortical-folding.md` (sulci, GM/WM ribbon and cerebellar
folia for P5/P6).

---

## 1. Goal and non-goals

### 1.1 Goal

Generate a randomised but anatomically plausible head and neck, render it as CT
and use it in three ways:

| # | Use | How |
|---|---|---|
| 1 | Look at it right away | in-memory MPR tab: volume + every structure as a voxel-mask ROI, no DICOM round trip (§6.2) |
| 2 | Produce DICOM test data | CT Image Storage series → folder, zip or any open connection (§7) |
| 3 | Test the app itself | small deterministic phantoms as `cargo test` fixtures, so tests that now need real clinical files (`SEG_TEST_FILE`, …) get a machine-independent counterpart (§9) |

**Purpose, stated once:** the phantom is **test data for software** (viewers,
anonymizer, defacing, contouring, RT tooling). It must look plausible on a
normal head window and have correct topology and plausible sizes. It is *not*
training data for image-analysis ML and does not need to fool a radiologist.
This sets the effort ceiling for the cortex and the skull base (§11, R1).

### 1.2 Non-goals (v1)

- No MR, no lesions/metastases, no contrast phase.
  Extension points exist for each (§4.5, §5.4, §12). Brain metastases have
  since been added by `plan-60-phantom-brain-metastases.md`.
- No body regions outside head and neck.
- No RT Plan or RT Dose generation. The RT objects that are exported are SEG and
  RTSTRUCT (§7.3), and nothing more.
- No scanner simulation (projections, reconstruction, beam hardening, metal
  artefacts). The image model is "ground truth → partial volume → PSF → noise".
- No GUI editor for the anatomy. Parameters come from a form and a seed.

---

## 2. Evaluation of the original plan: what changes and why

| Original plan | Here | Reason |
|---|---|---|
| Separate repo, 3 crates (`phantom-core/-anatomy/-ct`) | **One** workspace member crate `crates/phantom` with modules `core`, `anatomy`, `ct` | Three crates add publishing and versioning overhead and give no benefit while the only consumer is this app. The modality split stays as modules. A `mr` module comes later. |
| — | The repo becomes a cargo workspace (root package + `crates/phantom`) | Three reasons. (a) `[profile.dev.package.phantom] opt-level = 3`: voxelising 17 M voxels × 27 samples in an unoptimised debug build takes minutes, not seconds, and the app is normally run and tested in debug. This override works only for a separate crate. (b) The "no egui/dicom-rs" rule is then enforced by `Cargo.toml`, not by review. (c) It can still be split out later. |
| NRRD example + 3D Slicer for checking | The app's MPR/3D viewer is the inspection loop. NRRD is dropped. | Tuning the anatomy is the long, hard part. Doing it in the app's own viewer (ROI overlay, 3D mesh, windowing) gives a faster loop than exporting files. |
| DICOM export out of scope | **In scope (P2)** | It is cheap here: `DicomBackend::store_instance_object`, `dicomhelper::write::write_atomic`, the zip writer and the `2.25.` UID scheme already exist. |
| RTSTRUCT export "later" | SEG and RTSTRUCT in P3, right after CT export. The ROI list is extended with **head-and-neck OARs** (§4.3). | The app is an RT viewer. A phantom without parotids, chiasm, cochleae or pituitary is of little use for RT test data. |
| Labels = deepest structure only | Labels stay "deepest node". **ROIs are subtree closures** (§4.2). | An RT "Brain" contains the ventricles; "BODY" is everything that is not air. The raw label volume cannot express this, but the containment tree gives it for free. |
| Render 1 mm iso once, resample at export | **Render directly onto the export grid** (§5.3). The 1 mm grid is only the preview. | A real head CT is 512² at ~0.49 mm in-plane with 0.6–5 mm slices. Upsampling a 1 mm volume to 0.49 mm looks soft and wrong. Textures depend only on world position, so grids stay consistent anyway (the original plan already relies on this). Thick slices integrate over the slab (slice sensitivity profile) instead of being resampled. |
| "Byte-identical hash on every platform" | Byte-identical **per platform and toolchain**. The cross-platform guarantee covers labels only (§8). | `f64::sin`/`exp` go to the platform libm and are not bit-identical across OSes. The noise code avoids transcendentals, but SDF warps (bend, torus) use them. |
| Brick culling from "a quick distance bound" | Needs explicit **Lipschitz bookkeeping** per node (§5.2) | Smooth union, noise displacement and warps turn exact SDFs into bounds with Lipschitz constant > 1. Without tracking it, culling skips thin structures (dura, cortex, lens). |
| Sanity tests: 100 seeds at 1 mm in `cargo test` | 2–3 seeds at 4 mm in `cargo test`. The 100-seed run is `#[ignore]` (§9). | 100 × 17 M voxels does not fit a normal test run, even at opt-level 3. |
| `Volume<i16>`, x fastest, `f64` geometry | Kept. The app converts once to `ImageVolume` (`Array3<f32>`, `[nz, ny, nx]`, `(dz, dy, dx)`). | The memory layouts already match (x fastest = last index). i16 is what goes into the DICOM pixel data. The f32 copy is what every other volume in the app becomes too. No reason to bend the library to f32. (Answers open point 3.) |

Kept unchanged: SDF + containment tree, two-level labels (`StructureId` /
`Tissue`), seeded `PhantomParams` with serde, partial volume by supersampling,
separable Gaussian PSF, world-space textures, the `Feature` hook, in-house
noise, `rayon`, a cancellable progress callback, LPS + head-first-supine
default, origin at the AC–PC midpoint.

**Answers to the original open points:**
1. *Noise default:* **on, 4 HU** (decided), because it adds realism. It must
   be **correlated** noise: white noise filtered with the kernel PSF, not white
   per-voxel noise (§5.4). Tests that need clean images set it to 0.
2. *Ears:* keep the simple shell. It is cheap. Without it the 3D skin render
   looks wrong, and the defacing preview (plan-57) should see ears it does not
   cover.
3. *Data types:* see the last table row: i16 HU + u16 labels. No change.
4. *Crate naming:* a single crate `phantom`, no feature flags (§3).

---

## 3. Layout

```
Cargo.toml                    [workspace] members = [".", "crates/phantom"]
                              [profile.dev.package.phantom] opt-level = 3
crates/phantom/
  src/lib.rs
  src/core/      grid.rs volume.rs sdf/{prim,ops,warp}.rs noise.rs tree.rs
  src/anatomy/   params.rs build.rs  region/{scalp,skull,face,orbit,sinus,
                 brain,ventricles,fossa,spine,neck,vessels}.rs  ids.rs
  src/ct/        tissue_table.rs voxelize.rs psf.rs noise.rs render.rs
src/app/phantom_worker.rs     render on a worker thread → TaskResults
src/app/phantom_export.rs     Volume<i16> + Grid → DICOM objects (CT, later SEG/RTSTRUCT)
src/ui/phantom_tab.rs         form, presets, buttons
```

- `crates/phantom` depends only on `glam`, `rayon`, `rand` + `rand_chacha`,
  `serde`, `thiserror`. It has no `ndarray`, `egui` or `dicom-*`, and
  `cargo test -p phantom` runs on its own.
- Everything DICOM-specific (attributes, UIDs, SEG/RTSTRUCT encoding) lives in
  the app (`src/app/phantom_export.rs`), next to the existing writers.
- `CLAUDE.md` gets a line on the new workspace member, its no-GUI/no-DICOM rule
  and `cargo test --workspace`.

---

## 4. Anatomy model (`phantom::anatomy`)

### 4.1 Representation

As in the original plan: SDF primitives (ellipsoid, superquadric, capsule,
rounded box, torus segment, swept tube with varying radius), operations
(smooth union/intersection/subtraction, shell, noise displacement, bend/
taper/mirror), and a containment tree `{ id, name, tissue, sdf, children,
bbox, lipschitz }`. The deepest containing node wins. Siblings resolve in
declaration order.

New per node: **`lipschitz: f32`**, computed when the tree is built (×1 for
exact primitives, ×(1+k) for smooth blends, + the gradient bound of a noise
displacement, the warp's Jacobian bound). The voxeliser divides the SDF by it
to get a safe distance (§5.2).

### 4.2 Labels and ROIs

- `labels: Volume<u16>`: the deepest `StructureId` at the voxel centre, 0 = air
  outside the body.
- `StructureInfo { id, name, tg263_name, tissue, color, parent, roi: bool }`.
- **ROI masks are subtree closures.** The ROI for node N is the set of voxels
  whose label is in subtree(N). One label volume therefore yields BODY, Brain
  (with ventricles), Eye_L (with lens and vitreous), etc. `roi: false` hides
  pure modelling nodes (diploë, galea, …) from the ROI list. They stay labels.
- Names follow **TG-263** wherever such a name exists (`Brainstem`,
  `OpticNrv_L`, `Parotid_R`, `SpinalCord`, `Lens_L`, …). Both RTSTRUCT export
  and DVH tests need standard names.

### 4.3 Structures

The original plan's table (§4.2) is kept, with these additions, all needed as
head-and-neck OARs:

| Region | Added |
|---|---|
| Glands | parotid L/R, submandibular L/R, lacrimal L/R, pituitary, thyroid (upper pole only, if in FOV) |
| Neural | optic chiasm, optic tracts (short), cochlea L/R (small ellipsoid in the petrous bone), hippocampus L/R |
| Oral | oral cavity (as an RT ROI: union of tongue, floor of mouth, palate soft tissue). No lips ROI (decided in P4) |
| Neck | larynx (glottic/supraglottic as one ROI), constrictor muscles (one ROI), esophagus (upper part) |

### 4.4 Variation (`PhantomParams`)

As in the original plan: `from_seed(u64)`, every field overridable, serde
(JSON). Two additions:
- **`version: u32`** in the parameter file. A change to the anatomy code that
  alters the output for an existing seed bumps it, so a saved recipe can say
  "made with anatomy v3".
- **Named presets**: `adult_average`, `elderly_atrophy` (large ventricles,
  wide sulci), `young_adult`. Ranges stay tight enough that every seed is still
  a plausible adult.

### 4.5 Feature hook

Kept as in the original plan (`trait Feature { bounds, sdf, structure_id,
tissue, texture }`, inserted under its containing node, takes priority there).
Only the trait and its insertion into the tree are built now, with one test
feature (a sphere).

---

## 5. CT renderer (`phantom::ct`)

### 5.1 Pipeline

```
Anatomy + Grid ─► voxelize (bricks, rayon) ─► labels: Volume<u16>
                     │  adaptive supersampling near boundaries
                     └─► mean HU of the samples = partial volume (in-plane + slab)
                              ─► PSF (separable Gaussian, σxy, σz)
                              ─► + correlated noise (default 4 HU, 0 = off)
                              ─► round, clamp [-1024, 3071] ─► Volume<i16>
```

### 5.2 Voxelisation

- 8³ bricks in parallel. For each brick: evaluate the tree at the brick centre.
  If the safe distance (|SDF| / Lipschitz) of the deepest node and its
  siblings exceeds the brick's half-diagonal, fill the brick in one step.
- Otherwise, per voxel: evaluate at the centre. **Supersample only when the
  voxel lies near a boundary** (safe distance < half voxel diagonal), with 3×3
  in-plane × *k* along z. *k* follows the slice thickness (§5.3). Most voxels
  lie deep inside one tissue and need a single evaluation, which is what makes
  the time target reachable.
- Tree evaluation is pruned top-down by `bbox`: children are visited only when
  the parent contains the point.
- Sample offsets are a fixed stratified pattern (jittered with a seed derived
  from the voxel index), not free random draws. This keeps results independent
  of thread scheduling.
- Target: ≤ 15 s for the 1 mm preview grid and ≤ 60 s for a 512² × 0.5 mm CT,
  on an 8-core desktop, release or `opt-level = 3`. Measured in P0 (step 0.6), and the
  sampling strategy is adjusted if the target is missed.

### 5.3 Grids

- `Grid { dims, spacing, origin, direction }` as in the original plan, plus
  **`slab_thickness_mm`** (≥ slice spacing allowed: e.g. 3 mm slices every
  2 mm). The z-samples of a voxel cover the slab, not just the spacing.
- Grid presets in the UI:
  - *Preview*: 1 mm isotropic, axis-aligned.
  - *Head CT*: 512², FOV 250 mm, 0.625 mm slices.
  - *Thick*: 512², 5 mm slices.
  - *Custom*: matrix, FOV, thickness, increment, and gantry tilt / oblique
    IOP. Tilted and oblique stacks are a known source of geometry bugs, so the
    generator should be able to produce them.
- **Superseded by P9 (§7.4):** the recipe's grid becomes the *internal*
  grid (reference images and structures, axis-aligned). The scanner-like
  presets, the tilt and the shear move to a separate *export* grid in the
  export settings. *Custom* is dropped in favour of presets.

### 5.4 Tissue table, PSF, noise

- Tissue table as in the original plan (overridable, serde).
- Textures are world-space noise fields depending on the seed only.
- PSF presets `Soft` / `Standard` / `Bone` as σ in mm. The kernel is applied in
  voxel units derived from the grid spacing. Below ~0.3 voxel it is skipped
  (a no-op at 1 mm).
- Noise (`CtParams::noise_sigma_hu`, **default 4 HU**, on by default for
  realism): Gaussian white noise from `rand_chacha` seeded by `(seed, grid
  hash)`, filtered in-plane with the kernel's PSF, then rescaled to the
  requested σ. Noise belongs to the acquisition, so unlike the textures it may
  depend on the grid. It is seeded, so a noisy render is still deterministic
  (§8). `0` switches it off. Tests that need clean intensities (thresholds,
  exact HU per tissue) set it to `0` explicitly.

---

## 6. Integration into the app

### 6.1 Entry point and tab

- *Tools → Generate Phantom…* opens a `TabContent::Phantom` tab
  (`src/ui/phantom_tab.rs`), in the style of the anonymize tab:
  - Seed (with a 🎲 button) and preset.
  - A collapsible "Parameters" block (the `PhantomParams` fields, with "reset to
    seed value").
  - Grid preset, kernel and noise.
  - Load/Save recipe (JSON).
  - Buttons **Preview** and **Export…**.
- Patient identity is fixed and clearly synthetic: `PatientName =
  "PHANTOM^SEED_<seed>"`, `PatientID = "PH-<seed>"`, editable in the export
  dialog.

### 6.2 Preview: in-memory MPR tab

`phantom_worker::preview(params, grid, ct_params, tab_id, tx, ctx, cancel)`
follows the in-memory contract that `seg_worker` already uses:

1. `push_tab` a `TabContent::Mpr` with a synthetic `series_uid`
   (`phantom:<recipe hash>`), labelled `Phantom <seed>`.
2. Render, reporting progress as `MprBuildProgress { done: bricks, total }`.
   Cancel through an `Arc<AtomicBool>` checked in the progress callback; it
   is set when the tab closes.
3. `Volume<i16>` → `ImageVolume` (`Array3<f32>` `[nz, ny, nx]`, spacing
   `(dz, dy, dx)`, `origin` = centre of voxel 0, `iop` from `direction`,
   `modality = "CT"`, `slice_source = None`).
4. Send `SeriesViewerWl` (40/80 brain window), then `MprVolumeReady`.
5. Build ROI masks (§4.2) **cropped to each ROI's bounding box** (`SegMask`
   supports this). Uncropped, ~100 full-grid `Vec<bool>` would take ~1.7 GB at
   1 mm. Shift into MPR-local mm (patient − volume origin) **exactly once,
   here**. Send `Structures3DReady` with `StructureSource { modality:
   "PHANTOM", label: "Phantom <seed>", key: <recipe hash> }`, colours from
   `StructureInfo`. All ROIs start hidden except BODY, Brain, Eyes and
   SpinalCord, so ~100 meshes are not built at once
   (`structure_deferred_large` takes care of the big ones).
6. Do **not** send `SeriesViewerDone` (in-memory contract, see `CLAUDE.md`).

The preview tab has no SOP Instance UIDs, so instance-bound features (eye
button, defacing, "open attributes") are disabled there, as for any volume
without instances. They work on the exported series.

### 6.3 Workspaces

Later (P8): a phantom tab is restored from its recipe (`params + grid +
ct_params + anatomy version`) instead of from archive UIDs. This fits the JSON
recipe design of the workspace feature without storing pixel data.

---

## 7. DICOM export (`src/app/phantom_export.rs`)

### 7.1 Destinations

The same choices as the anonymizer's `Destination` (minus
`ReplaceOriginals`):

- **Folder**: `write_atomic`.
- **Zip**: the existing zip writer.
- **A connection**: `Arc<dyn DicomBackend>::store_instance_object`. This
  covers the folder store, C-STORE and STOW. After a store into the open
  folder connection, the tree refreshes through the existing change feed.

### 7.2 CT series

- SOP class CT Image Storage, one instance per slice, uncompressed explicit
  VR little endian.
- Pixel data as **unsigned 16-bit** (`PixelRepresentation 0`) with
  `RescaleIntercept −1024`, slope 1. This is the most common vendor
  convention and the one most likely to break naïve readers. An option offers
  signed with intercept 0.
- Geometry from the `Grid`: IPP per slice, IOP from `direction`,
  PixelSpacing, SliceThickness = slab thickness, SpacingBetweenSlices,
  SliceLocation, PatientPosition `HFS`, FrameOfReferenceUID shared by
  everything exported from one recipe.
- **Scanner-like headers.** The series should look like what a CT scanner
  writes, so software that expects acquired data accepts it:
  - `ImageType = ORIGINAL\PRIMARY\AXIAL`.
  - The CT Image and General Equipment attributes a scanner fills: KVP,
    XRayTubeCurrent/Exposure, ConvolutionKernel (generic names `SOFT` /
    `STANDARD` / `BONE` from the PSF preset), DataCollectionDiameter,
    ReconstructionDiameter (= FOV), GantryDetectorTilt (from the grid),
    TableHeight, Rows/Columns, window presets (brain, bone), AcquisitionNumber
    and InstanceNumber.
  - `Manufacturer = "IHERO"`, `ManufacturerModelName = "Phantom"`,
    `SoftwareVersions = <app version>, anatomy v<n>`. No brand names. The
    manufacturer string becomes a setting later.
- **Synthetic flag.** `SyntheticData (0008,001C) = YES` in every instance (SOP
  Common module, the standard's attribute for "not a faithful representation
  of acquired data"). This flag, the `PHANTOM^…` patient name and the
  `SeriesDescription "Phantom seed <n>"` keep a phantom from being mistaken
  for a patient in a real archive. Everything else looks acquired.
- **UIDs:** `2.25.` from `sha256(recipe hash ‖ export salt ‖ role ‖ index)`.
  The salt is random per export by default, so exporting the same seed twice
  does not collide in an archive. An option "deterministic UIDs" (salt = 0) is
  there for test fixtures. Same scheme as `deident/uids.rs`.
  **Changed by P9 (§7.4):** study and frame of reference no longer take the
  salt. They stay fixed per phantom, so several exports form one data set.

### 7.3 SEG and RTSTRUCT (P3)

- **SEG**: one segment per ROI (§4.2), binary, bit-packed, frames for the
  occupied slices only, referencing the CT series. TG-263 names and the
  `StructureInfo` colours (CIELab conversion).
- **RTSTRUCT**: contours per slice from each ROI mask by marching squares on
  the label slice, with holes encoded per plan-48. One ROI per `roi: true`
  node, `RTROIInterpretedType` (EXTERNAL for BODY, ORGAN otherwise).
- Both are checked by round trip (§9): export → read with the app's own
  `seg_worker`/`rtstruct_worker` parsers → compare against the label volume.

---

### 7.4 Export grid and HDSS (P9)

**Use case.** Testing how treatment planning systems (TPS) import IHE-RO
**HDSS** structure sets. The phantom is worked on at a fine resolution
(images and structures, e.g. 1 mm). A TPS gets a coarse image set (e.g. 5 mm)
with an HDSS structure set whose contours keep the fine resolution. The
contours shown in the TPS are then compared against the fine reference: in
this viewer on the internal CT, or later on a simulated MR (§10, after P8).
Several exports of one phantom (different image grids, BRTO or HDSS) belong
to **one data set**, so they can also be compared against each other.

**Two grids.**

- **Internal grid** = the recipe's grid (*Preview* 1 mm, *Quick* 2 mm),
  axis-aligned. The preview tab shows the CT and the structures on it (§6.2,
  unchanged). It is the reference, and with HDSS it is also the contour
  grid.
- **Export grid** = a new export setting. The exported CT is **rendered again**
  on it from the anatomy (not resampled from the internal volume), so the
  slices get proper partial volume over their own slab thickness.

**Export grid presets** (form: *Image grid*):

| Preset | Matrix / FOV | Slice spacing = thickness |
|---|---|---|
| *Internal grid* | as the internal grid | as the internal grid (no second render) |
| 512² × 0.625 mm | 512², 250 mm | 0.625 mm |
| 512² × 1 mm | 512², 250 mm | 1 mm |
| 512² × 2 mm | 512², 250 mm | 2 mm |
| 512² × 3 mm | 512², 250 mm | 3 mm |
| 512² × 5 mm | 512², 250 mm | 5 mm |

The 512² presets are centred in-plane on the head (as `ct_grid` now). Their
first slice lies on the internal grid's first plane, so when the spacing is a
whole multiple of the internal spacing, every CT slice centre is a plane of
the internal grid (the reference's `aligned_slice_count`). The form warns
when it is not (e.g. 3 mm slices on a 2 mm internal grid).

**Export geometry** (form: *Geometry*), relative to the internal grid:

- *Axial*: axis-aligned (default).
- *Tilted*: an orthogonal stack in a rotated orientation. Rotation angles
  about the patient L–R, A–P and S–I axes, in degrees. `Grid` already
  expresses this (`direction`); IOP becomes oblique and the slices stack
  along their normal.
- *Sheared (gantry tilt)*: the image planes are tilted by an angle about the
  L–R axis, but the slices advance along S–I (the table feed), so the stack
  direction is not the plane normal. `GantryDetectorTilt` = the angle. Needs
  a shear term in `Grid` (§13.3): the slice step becomes its own vector, the
  slab stays along the plane normal. *Tilted* and *Sheared* exclude each
  other.

Frame of reference, patient position and anatomy stay the same. Only the
image grid moves in patient space.

**RT Structure Set profile** (form: *RT Structure Set*):

- **BRTO** (as P3): contours on the export CT slices, traced from the labels
  of the export render, each referencing its slice. For a tilted or sheared
  export they lie in the oblique image planes.
- **HDSS**: contours on the **internal grid's** planes, traced from the
  internal labels. They are exactly the structures the preview shows. With
  an axial export and an aligned spacing, each CT slice centre is a contour
  plane; with a tilted or sheared export the contour planes stay axial and
  cross the images. That is intended: it tests whether a TPS handles
  contours that are not coplanar with the images.

The orientation modes and the 512² plane matrix of the reference writer are
dropped: the planes are always the internal grid, at its own in-plane
spacing. *Object orientation* is not needed for this use case (§12).

**Internal labels for HDSS.** A label-only pass, `phantom::render_labels(&Anatomy,
&Grid)`, is added: a voxel's label is the structure at its centre (§5.2), so
it skips the supersampling, PSF and noise of the HU path and gives the
**same labels as the full render**. A test asserts that. The export runs it
on the internal grid, so it needs no preview tab.

**RTSTRUCT encoding (HDSS).**

- Per ROI, in its ROI Contour item, one Source Pixel Planes Characteristics
  Sequence (3006,004A) item, the same for every ROI: Pixel Spacing (row,
  col), Spacing Between Slices, Image Orientation (Patient), Image Position
  (Patient) of plane 0's first voxel, Number of Frames (planes), Rows,
  Columns, all from the internal grid.
- Contours carry **no** Contour Image Sequence.
- Referenced Frame of Reference Sequence as in BRTO: frame of reference →
  study → exported CT series → **every CT image**.
- **Source Series Information Sequence (3006,004C)**, `R+` for HDSS: one item
  for the exported CT series (Modality, Series Date, Series Time, Series
  Description, Series Number, Series Instance UID, all Type 1 with values;
  missing values fail the export). **Also added to BRTO** (the reference
  writes it in both).
- Contour type and holes as in P3 (`CLOSED_PLANAR`, optional
  `CLOSEDPLANAR_XOR`).
- An ROI with no contour keeps its Structure Set ROI and observation items,
  so ROI numbers match across exports. Contour Sequence is then omitted.

**SEG** stays on the export grid: its frames reference the CT images.

**UIDs.** Study, frame of reference and patient are **fixed per phantom**:
derived from the anatomy (seed + `PhantomParams`) and the patient ID, without
the export salt, the grid or the CT settings. Series and instance UIDs keep
the salt (random by default, 0 with "same UIDs on every export") and also
take the export grid, geometry and profile. Each export therefore adds new
series to the same study and frame of reference. With "same UIDs" ticked,
re-exporting identical settings overwrites, as now.

**Series descriptions** name the grid and the profile, so the series can be
told apart in a TPS, e.g. `Phantom seed 7 CT 5 mm tilt 15°` and
`Phantom seed 7 RTSS HDSS 1 mm`.

**Viewer side.** `rtstruct_worker` already reads ROI-level SPPC and accepts
contours without image references (`has_roi_level_source_pixel_planes`).
**Risk:** the series loader stacks slices along the plane normal; a sheared
stack probably does not load correctly in MPR today. Check this before 9.5,
and if so, the sheared round-trip test compares geometry per instance
(IPP/IOP) instead of through `ImageVolume`, and the viewer fix gets its own
plan.

**Tests.**

- `render_labels` equals the labels of the full render (several grids,
  including oblique).
- HDSS round trip through `rtstruct_worker`: every internal-grid voxel in and
  around an ROI lies inside the contours of its plane exactly when it is in
  the ROI. A 5 mm CT on a 1 mm internal grid gives five times the contour
  planes of BRTO, and every CT slice centre is a contour plane.
- Source Series Information matches the exported CT.
- Two exports with different export grids share study and frame of
  reference and have different series UIDs.
- Tilted export: CT round trip as in P2 (IOP oblique, geometry within
  rounding); BRTO contours lie in their image planes.
- Sheared export: `Grid` index ↔ world with shear; IPP steps along S–I,
  `GantryDetectorTilt` matches.

## 8. Determinism

- Same platform + toolchain + seed + params + grid ⇒ byte-identical
  `Volume<i16>` and `Volume<u16>`. Hashes are asserted per platform in tests.
- Noise and sample patterns use only integer hashing and polynomial
  interpolation, never `sin`/`exp`. Warps that need trigonometry evaluate it
  once at tree build time (rotation matrices), not per sample.
- No dependence on thread scheduling (per-voxel purity, §5.2).
- Labels are expected to match across platforms. A one-voxel difference on a
  knife-edge boundary is tolerated in that cross-platform check, and only
  there.

---

## 9. Testing

Within the repo's rule: machine-independent, no fixture paths.

- **`cargo test -p phantom`** (fast because of opt-level 3):
  - SDF primitives (distance and gradient correctness) and the Lipschitz
    bounds (sampled: |∇f| ≤ L).
  - Grid index ↔ world conversions, including oblique and tilted grids.
  - Containment: a child's samples always lie inside the parent.
  - Determinism hash for one seed at 4 mm.
  - Brick culling equals brute force on a 4 mm grid.
  - Anatomical sanity for 2–3 seeds at 4 mm, with wide tolerances
    (intracranial volume, brain volume, globe diameter, cord diameter).
- **`#[ignore]` sanity suite**: 100 seeds at 1 mm, measuring the ranges of the
  original plan's table (plus parotid 15–35 ml, brainstem 20–35 ml). Run
  before a release or after anatomy changes: `cargo test --release -p phantom
  -- --ignored`.
- **App tests** (`cargo test`), using a 4 mm phantom as fixture:
  - Export → `FilesystemBackend` in a temp dir → series load path →
    `ImageVolume` equals the rendered volume (geometry and HU within rounding).
  - Same with one slice removed, which exercises `slice_lattice`/missing-slice
    handling.
  - Same with a tilted grid.
  - P3: SEG and RTSTRUCT round trips.
- **Manual GUI checklist** per milestone (preview tab, ROI overlay, 3D,
  export to the folder connection, reopen from the tree).

---

## 10. Implementation order

Three rules set the order:

1. **Infrastructure before anatomy.** All plumbing (render, preview, CT, SEG,
   RTSTRUCT export) is done on the placeholder head first. The anatomy phases
   are open-ended and timeboxed. Whenever they stop, everything they produced
   can already be viewed and exported.
2. **Anatomy from the outside in**, along the containment tree. A child is
   shaped from its parent. For example, the brain is the intracranial cavity
   offset inward by the CSF layer, so the two cannot collide, and tuning the
   brain cannot break the skull.
3. **Parameters grow with the anatomy.** `PhantomParams` exists from step 0.5
   on. Each region adds its fields when it is built, instead of hardcoding
   constants and retrofitting variation at the end.

Each step ends green (`cargo build`, `clippy --all-targets`, `test
--workspace`) and is its own commit. Steps marked 👁 end with a manual GUI
check by the user.

### P0: library core (no app changes except the workspace)

| Step | Content | Done when |
|---|---|---|
| 0.1 | Turn the repo into a workspace: empty `crates/phantom`, profile override, `CLAUDE.md` line. Check `build.rs`, CI and the `run`/`verify` skills (R4) | App builds and runs unchanged |
| 0.2 | `Grid`, `Volume<T>`, index ↔ world, `slice_z` | Tests incl. oblique and tilted grids |
| 0.3 | SDF primitives, operations, warps, **Lipschitz tracking** | Distance/gradient tests, sampled \|∇f\| ≤ L |
| 0.4 | Integer-hash noise (value, gradient, ridged, fBm) | Determinism + range tests |
| 0.5 | Structure tree (deepest wins, bbox pruning), `StructureInfo`, subtree-closure ROIs, `PhantomParams` skeleton | Containment tests |
| 0.6 | Voxeliser: brute force first, then adaptive supersampling, then brick culling. Placeholder head (skin, skull, CSF, brain, eyes) | Culled == brute force on 4 mm. **Timing measured: decision point for §5.2's targets** |
| 0.7 | CT stage: tissue table, textures, PSF, correlated noise, i16 clamp | Determinism hash test |

### P1: preview in the app 👁

| Step | Content | Done when |
|---|---|---|
| 1.1 | `Volume<i16>` → `ImageVolume` conversion. `phantom_worker` with a hardcoded seed. *Tools → Generate Phantom* opens the MPR tab directly | Placeholder head scrolls in MPR, correct orientation labels |
| 1.2 | Cropped ROI masks → `Structures3DReady`, default visibility | ROIs overlay correctly in all three planes and in 3D |
| 1.3 | Progress + cancel on tab close | Closing mid-render frees the worker |
| 1.4 | `phantom_tab` form: seed, presets, grid presets, kernel, noise, recipe load/save | Form drives the preview |

### P2: CT export 👁

| Step | Content | Done when |
|---|---|---|
| 2.1 | `phantom_export`: CT objects, scanner-like headers, `SyntheticData`, UIDs, to a folder | App test: export → `FilesystemBackend` → load → equals the render |
| 2.2 | Missing-slice and tilted-grid round-trip tests | Tests green |
| 2.3 | Zip and connection destinations | Export appears in the tree and reopens |

### P3: SEG and RTSTRUCT export 👁

| Step | Content | Done when |
|---|---|---|
| 3.1 | SEG writer | Round trip through `seg_worker` parsing equals the ROI masks |
| 3.2 | Marching squares + plan-48 holes, RTSTRUCT writer | Round trip through `rtstruct_worker` within ½ voxel |

### P4–P7: anatomy 👁 (each step: build, tune in the preview, add its params and 4 mm sanity checks)

| Phase | Steps in order | Result |
|---|---|---|
| P4 Head envelope | skin/fat/scalp → 3-layer vault **plus a coarse skull base** (closes the intracranial cavity) → orbits + globes → nose, maxilla, mandible, teeth → sinuses → ears | Recognisable head, defacing testable |
| P5 Cerebrum | brain = cavity − CSF layer → hemispheres → **cortical folding + WM/GM split + landmark fissures as one unit (plan 59 §5, steps 1–5, timeboxed)** → ventricles → deep GM, CC, hippocampi → falx | Plausible axial slices |
| P6 Skull base + posterior fossa | refine fossae, petrous ridges, clivus, sella → mastoids, cochleae → pituitary, chiasm → tentorium → cerebellum (folia: plan 59 §3.7), brainstem → cisterns | Plausible midline sagittal |
| P7 Neck | C1–C7 + discs → canal + cord → airway → muscles → vessels → glands, larynx, oesophagus | Complete FOV, full OAR list |

### P9: export grid and HDSS 👁

| Step | Content | Done when |
|---|---|---|
| 9.1 ✅ | UIDs: study, frame of reference and patient fixed per phantom; series/instances take salt + export settings (§7.4) | Test: two exports with different settings share study and frame of reference, differ in series |
| 9.2 ✅ | Export grid presets (axial) in the export settings; the export renders on them; the recipe's grid becomes the internal grid (Preview/Quick); old recipes with *Head CT*/*Thick* load as internal *Preview* + that export preset | 5 mm export of a 1 mm phantom; slice centres on internal planes; warning for unaligned spacing |
| 9.3 ✅ | Source Series Information Sequence (3006,004C) in the BRTO export; series descriptions with grid and profile | Test: item matches the CT series; missing values fail the export |
| 9.4 ✅ | `render_labels`; HDSS RTSTRUCT encoding; *RT Structure Set: BRTO / HDSS* in the form | `render_labels` equals the full render; HDSS round trip on the internal planes; 5 mm CT + 1 mm contours |
| 9.5 ✅ | *Tilted* export geometry (rotation angles) | CT and BRTO round trip with oblique IOP; HDSS planes stay axial |
| 9.6 ✅ | Shear term in `Grid` (slice step vector, slab along the normal); *Sheared (gantry tilt)* export geometry. First check whether the series loader handles a sheared stack (§7.4, risk) | `Grid` tests with shear; IPP steps along S–I; `GantryDetectorTilt` set |

Independent of the anatomy phases. 9.1–9.4 give the HDSS use case on axial
data; 9.5 and 9.6 add the geometry variants.

### P8: polish

Variation presets, `#[ignore]` 100-seed suite, performance pass, recipe in
workspaces (§6.3), manufacturer string as a setting, rustdoc, user
documentation in `doc/`.

Later, each its own plan: MR (`phantom::mr`, tissue → T1/T2/PD + signal
equation from TR/TE/TI, bias field, so `model::mr_acquisition` can be tested on
it, including **radial acquisitions** as fixtures for `detect_radial`),
lesions (brain metastases: plan 60, implemented), contrast phases, multi-frame (Enhanced) CT
export.

---

## 11. Risks

- **R1: cortex and skull base realism (P5/P6).** Ridged-noise displacement
  gives "folded", not "gyral": it has no consistent sulcal depth and no
  recognisable central sulcus. Plan 59 replaces it with sulci carved as
  depth-banded sheets into a smooth hull, plus explicit landmark sulci, which
  addresses both. Still timebox P5 and P6. Do not start chasing photorealism.
- **R2: performance in debug builds.** Mitigated by the per-package
  opt-level. If P0 timing misses §5.2's targets, reduce the supersampling
  first and parallelise second.
- **R3: ~100 ROIs in the viewer.** Mesh building, the ROI table and the DVH
  side-arrays all scale with the structure count. Default visibility (§6.2)
  and plan-11 grouping keep it usable. The structure-index invariant
  (`CLAUDE.md`) applies: the phantom sends structures in one fixed order and
  never reorders them.
- **R4: the workspace switch.** Paths in CI, `build.rs` and the `run`/`verify`
  skills assume a single package. Check them first, in step 0.1.

---

## 12. Open points

Decided: no RT Plan/Dose (§1.2); scanner-like CT headers with
`SyntheticData = YES` and `Manufacturer = "IHERO"` (§7.2); noise on by
default (§5.4); export grid and HDSS contour export as P9 (§7.4); `CLOSEDPLANAR_XOR` is
opt-in, `CLOSED_PLANAR` with nested holes is the default (§13.5).

Decided for P9 (§7.4): internal grid (recipe) vs export grid (export
settings, presets only); BRTO on the export grid or HDSS on the internal
grid, one per export (several exports form one data set); study and frame
of reference fixed per phantom; tilted and sheared export geometry; HDSS
planes are always the internal grid, so the reference writer's orientation
modes and *object orientation* are not needed; SEG stays on the export grid.

Still open:

1. **Extra markers.** The reference also writes `QualityControlSubject = YES`
   and `ContentQualification = RESEARCH`. Adopt them for all phantom
   objects, for the RTSTRUCT only, or not at all (the CT should look
   scanner-like, §7.2)?
2. **Sheared stacks in the viewer** (§7.4, risk): confirmed in 9.6 that the
   series loader does not handle them. The fix is
   `plan-62-sheared-stacks.md` (proposal).
3. **MR as the reference image** (its own plan, §10): it renders on the
   internal grid, so HDSS contours compare against it the same way as
   against the internal CT.

---

## 13. Implementation notes (P0–P6)

Where the code departs from the text above:

- **Module layout.** `crates/phantom/src` is flat (`aabb`, `grid`, `volume`,
  `sdf`, `noise`, `rng`, `tree`, `tissue`, `anatomy`, `ct`, `roi`) instead of
  `core/ anatomy/ ct/` folders. A module named `core` would shadow the `core`
  crate.
- **No `rand`/`rand_chacha`.** Parameters are drawn with an in-house
  SplitMix64 (`rng.rs`). It is integer-only, so it is platform-independent and
  no dependency update can change a phantom. Gaussian noise is an Irwin–Hall
  sum, so it needs no transcendental functions either.
- **Exact ellipsoid distance.** The usual closed-form ellipsoid SDF has
  gradients up to ~30 inside eccentric ellipsoids, which breaks the Lipschitz
  culling (§5.2). `sdf::ellipsoid_distance` solves for the exact distance
  (Newton on Eberly's root function, in f64), so its Lipschitz constant is 1
  and offsets (skull, CSF, cortex) are true distances.
- **Supersampling is 2 × 2 × k**, not 3 × 3 × k (§5.2). At 1 mm the render
  takes 3.5–4.5 s with 2³ samples and 18 s with 3³. With jitter, PSF and noise
  on top, the coarser partial-volume steps are not visible.
- **Bounds by sampling.** `Anatomy::bounds` samples the label field on a 3 mm
  lattice. Node boxes are loose: a smooth union grows its box by the full
  blend width, which rendered 29 M voxels instead of 12 M.
- **Skull is a solid node behind the intracranial node.** The intracranial
  node is an earlier sibling and claims the inside. A shell `outer − cavity`
  left a measure-zero gap where both distances are exactly 0.
- **Cancel on tab close.** `tab_pending.workers` holds a `CancelOnDrop` per
  phantom tab. Every path that forgets a closed tab drops it, which sets the
  worker's flag.
- **Workspaces skip phantom tabs** until P8 restores them from the recipe.
- **Grid presets.** P1 already has Preview (1 mm), Quick (2 mm), Head CT
  (512², 0.625 mm) and Thick (512², 5 mm). Custom and tilted grids follow with
  export (P2).

### 13.1 Inspecting a phantom without the GUI

`cargo run --release -p phantom --example render_slices -- <seed> <mm> <out_dir>`
renders the default recipe and prints the render time, then voxel count and
mean ± SD of HU per structure, and writes `axial.png` (through the AC–PC
origin), `coronal.png` and `sagittal.png` in a brain window. Use it for
anatomy tuning (P4–P7) and sanity checks: Claude can open the PNGs itself, so
the GUI is only needed for the manual checklists. Reference at seed 0, 1 mm:
grid 194 × 224 × 285, ~4 s; white matter 28 ± 4 HU, ventricles ~10 HU, brain
~1.33 L.

### 13.2 P1 manual check (pending)

`cargo run`, no dataset needed:

1. *Tools → Generate Phantom…* opens the form under "Misc." with a random
   seed; choosing it again focuses the same tab.
2. **▶ Preview** with *Preview — 1 mm*: a tab "Phantom <seed>" appears under
   the patient `PHANTOM^SEED_<seed>`, with a progress bar, ready in seconds.
3. Orientation: axial shows the face anterior (top) and the patient's left on
   screen right, with eyes and ventricles in place; sagittal shows the face on
   the left and the neck going down. Orientation labels are correct.
4. ROIs: External, Brain, Eye_L, Eye_R visible; Skull, Lens_L/R and
   Ventricles_Lat hidden. Each one, toggled on, sits on its tissue in all three
   planes and in 3D, and Brain includes the ventricles.
5. Cancel: preview *Head CT — 512²* (~160 M voxels) and close the tab while
   it renders. CPU use drops and the log says "render cancelled".
6. Form: the same recipe again focuses its tab; a new seed or 🎲 opens a new
   one; an edited parameter shows "(parameters edited)" and enables **Reset
   parameters**; a saved recipe, loaded back, restores the form.
7. Kernel/noise: noise off with the Bone kernel gives a clean, sharp image;
   the default is grainy (4 HU).
8. Saving a workspace with a phantom tab open still works; the phantom tab is
   left out.

Logs: `[PHANTOM]` lines in `<config_dir>/logs/`.

### 13.3 P2 (CT export)

- `app/phantom_export.rs`: `CtSeries::slice(k)` builds one CT Image Storage
  instance (explicit VR LE). `ExportUids` derives every UID as `2.25.` +
  sha256(recipe fingerprint ‖ salt ‖ role ‖ index). The salt is random per
  export, or 0 with "same UIDs on every export". Destinations: folder
  (`write_atomic`, store layout `PatientStudySeries`, files `CT_0001.dcm`…),
  zip (staged in temp, then `run_zip`), or the active connection
  (`store_shard` in the backend's chunk size).
- The export renders on the form's grid preset, so pick *Head CT* or *Thick*
  for scanner-like data. Head CT holds ~1.5 GB at the peak (f32 HU + noise
  field + labels); rendering in slabs is a P8 performance item.
- `seg_worker::load_series_volume` was split out of `load_source_volume`, so
  the round-trip tests load an exported series exactly the way a viewer does.
- **Not done:** a *Custom* grid preset (matrix, FOV, thickness, increment,
  oblique IOP) in the form. Oblique export is tested at the code level only.
  True **gantry tilt** (a sheared stack: slices shifted along z while the
  image plane is tilted) cannot be expressed by `Grid`, which allows only
  rotations. It needs a shear term in `Grid` and is left open.

### 13.4 P2 manual check (pending)

1. Phantom form → **Export DICOM** section: patient name/ID default to
   `PHANTOM^SEED_<n>` / `PH-<n>` and follow the seed (🎲) until edited.
2. Grid *Thick — 512², 5 mm*, destination **Folder…**: progress
   "Rendering… / Writing…", then "N images written to <folder>". The folder
   holds `<patient>/<study>/<series>/CT_0001.dcm …`.
3. Open that folder as a connection (or drop the files into an open one).
   The series appears under `PHANTOM^SEED_<n>` and opens in MPR with the
   same anatomy as the preview, window 40/80, HFS orientation labels.
4. Attribute view of one instance: `SyntheticData = YES`,
   `ImageType ORIGINAL\PRIMARY\AXIAL`, Manufacturer `IHERO`, kernel name,
   rescale intercept −1024, window presets BRAIN/BONE.
5. **Zip file…** gives an archive with the same tree inside.
6. **Active connection** with a folder connection active: the series shows up
   in the tree (after the change feed or a refresh). With a DIMSE/DICOMweb
   connection: it is stored there, and failures are counted in the message.
7. Export the same seed twice without "Same UIDs": two separate series, no
   collision. With it ticked, the second export overwrites the first.
8. Close the phantom form during an export: the export stops (log line
   "export cancelled" or no further files).

### 13.5 P3 (SEG and RTSTRUCT)

- `phantom_export` is a directory module now. `Header` holds what every
  instance of an export shares (patient, study, dates, equipment, UIDs,
  `SyntheticData`); `CtSeries`, `seg::build` and `rtstruct::build` add their
  IOD-specific parts. `ExportSet` = CT slices (built one at a time) + the
  extra objects. Folder, zip and connection writers handle all of them;
  the connection gets one shard per SOP class.
- **SEG** (series 2, `SEG.dcm`): binary, one segment per ROI, frames only on
  the slices an ROI occupies, full CT frame size, bits packed across frames.
  Per-frame: derivation image (CT slice), plane position, segment number,
  dimension index values (segment, slice). Shared: pixel measures,
  orientation. Referenced Series Sequence → CT, so the SEG viewer finds its
  background. Segment codes are SNOMED CT from a small table in `seg.rs`
  (laterality as a type modifier); the colour is converted to DICOM CIELab.
- **RTSTRUCT** (series 3, `RTSTRUCT.dcm`): contours per ROI and CT slice from
  `phantom::contour::trace` (marching squares, 4-connected; vertices halfway
  between pixel centres, straight runs dropped). Holes are nested loops
  (wound the other way). **Contour type is configurable**
  (`PhantomExportSettings::flag_xor_holes`, form: *Holes*): off (default),
  every contour is `CLOSED_PLANAR` and consumers read the nesting as XOR,
  as they always have; on, an ROI with any hole has all its contours typed
  `CLOSEDPLANAR_XOR` (plan-48). The explicit type is a late addition to the
  standard that most consumers do not support yet, hence off by default.
  ROI Number = structure id.
- Round trips go through the viewer's own parsers (`parse_seg_instance` +
  `materialize_segments`, `structures_from_rtstruct_standalone`). SEG voxels
  match the ROI masks exactly. Every voxel in and around an ROI lies inside
  its contours (even-odd) exactly when it is in the ROI.
- Cost at Head CT (512² × 461, debug build): masks 0.4 s, SEG 3.8 s / 32 MB,
  RTSTRUCT 2.4 s / 15 MB (`#[ignore]` test `head_ct_structures_timing`).
- Later: once the anatomy has ~100 structures, the SNOMED codes belong in
  `StructureInfo` next to the TG-263 names, not in a table in the exporter.

### 13.6 P3 manual check (pending)

1. Export (any destination) with both *Also write* boxes ticked: the done
   message counts CT slices + 2. The study holds three series: CT (1), SEG
   (2), RTSTRUCT (3).
2. Open the SEG from the tree: it opens over the phantom CT with one segment
   per ROI (External, Skull, Brain, Ventricles_Lat, Eye_L/R, Lens_L/R), in
   the right colours, lying on the anatomy.
3. Open the RTSTRUCT: same ROIs as contours. The skull shows as a ring (its
   inner surface is a hole, not filled). Brain contains the ventricles.
   Attribute view: every Contour Geometric Type is `CLOSED_PLANAR`. Export
   again with *Holes* ticked: the skull's contours are `CLOSEDPLANAR_XOR`,
   all other ROIs' stay `CLOSED_PLANAR`, and the viewer shows the same ring.
4. With the CT open, the RT bundle / patient overview links CT, SEG and
   RTSTRUCT (same frame of reference and study).
5. Untick both boxes: only the CT is written.

### 13.7 P4 (head envelope)

- **Layout.** `anatomy` is a directory module: `mod.rs` (parameters,
  `Anatomy`, bounds) and `head.rs` (the tree). `ANATOMY_VERSION` is 2. A
  recipe saved with an older version loads with a notice and is marked v2
  (`PhantomRecipe::upgrade_anatomy`): the head it gives is not the one it
  was saved with, and the export must not claim the old version.
- **Tree.** `external` → [`nasal_cavity` (air: cavity with septum and
  turbinates, nostrils, choanae, nasopharynx), `ear_canals`, `subcutaneous`
  → [`cartilage` (nose, auricles), `optic_nerve_l/r`, `orbit_l/r` (fat →
  eye, recti, lacrimal gland), `soft_tissue` → [`intracranial` → brain …,
  `teeth` → `enamel`, `skull` → [`sinuses`, `diploe`, `face_bone_core`],
  `mandible` → `mandible_core`, `oral_cavity` → `oral_air`]]].
  - Air passages are first siblings, so they carve through everything after
    them.
  - The sinuses are children of the skull, cut so a 1.5 mm wall always
    remains towards the brain, the orbits and the nasal cavity.
  - The orbits hang under `subcutaneous`, not `soft_tissue`: lids have next
    to no fat, and under the soft-tissue inset the cornea was clipped.
- **Cranial base (coarse).** The cavity is the vault ellipsoid floored at the
  orbital roofs, plus an olfactory groove, middle fossae, sella, posterior
  fossa and a brainstem channel, minus the petrous ridges. The skull is that
  cavity's offset plus sphenoid body, clivus, petrous ridges, mastoids and
  bony ear canals. P6 refines it; the foramen magnum is still closed.
- **Face.** The skin is the facial skeleton offset by 0.6 × the face soft
  tissue, blended with the cranium, temples, cheeks, closed lids, the
  mandible's offset, the mouth floor, nose, lips, ears and neck. Building it
  from the bones keeps skin and skeleton consistent when parameters change.
  The scalp is the whole cavity's offset, base included: the bone is clipped
  to the skin, and when the scalp followed only the vault, the posterior
  fossa's bone stuck out and left the skull open at the back. A test checks
  the bony shell all round for several seeds.
- **Average landmarks** (mm from AC, z): eye centres −30, nasion −18,
  nose tip ≈ −55, palate −64 to −70, occlusal plane −90, gonion −104,
  menton −138, ear canals −46. The first draft had the teeth 10 mm higher,
  which left no room for the maxillary sinuses.
- **Teeth.** 32 teeth on two elliptic arches. Each tooth is a rounded crown
  (enamel) plus a tapering root, tilted labially at the front.
  `missing_teeth` is a bitmask in FDI quadrant order (`tooth_bit`). The
  draw: third molars 35 %, other molars 6 %, premolars 4 %, the rest 1.5 %.
- **New ROIs.**
  - TG-263: `OpticNrv_L/R`, `Glnd_Lacrimal_L/R`, `Bone_Mandible`,
    `Cavity_Oral`. No `Lips` ROI: the lips are part of the face's shape
    only.
  - Not TG-263: `Teeth`.
  - Sinuses, nasal cavity, cartilage, orbital fat, the recti and the marrow
    are modelling layers, not ROIs. Their TG-263 names were not verified.
- **New parameters:** `face_soft_tissue_mm`, `nose_length_mm`,
  `nose_projection_mm`, `frontal_sinus_scale` (0 = aplasia, drawn for 5 %),
  `maxillary_sinus_scale`, `mandible_width_mm`, `ear_length_mm`,
  `ear_protrusion_deg`, `missing_teeth`. All of them are in the form; the
  form shows missing teeth as a count with *Restore all*.
- **Performance.** The first P4 head took 37 s at 1 mm and 80 s for Head CT.
  Four changes, none of which alters a single voxel, bring it to **7 s at
  1 mm** (13 M voxels) and **43 s for Head CT** (512² × 461) on 8 cores,
  inside §5.2's targets:
  - **Box lower bound.** `Sdf::bbox` now also promises
    `f(p) ≥ dist(p, box)` outside the box. Unions and subtractions keep each
    operand's box (`Part`) and skip operands that cannot change the value.
    The function is unchanged; a test compares it with plain evaluation. To
    keep the promise, an intersection's box is its smallest operand's box,
    not the intersection of the boxes.
  - **`Node::inset`.** A layer under its parent's surface (fat under the
    skin, soft tissue under the fat, white matter, marrow) reuses the
    parent's value instead of evaluating the envelope again.
  - **Octant subdivision.** A brick that a boundary crosses is split
    recursively. Its uniform octants are filled in one step, so per-voxel
    work stays near the boundary.
  - **Ball context.** Supersampling the boundary voxels was two thirds of
    the time. `StructureTree::classify` returns what the voxel's uniformity
    test learned: the nodes that contain the whole voxel and the siblings
    that miss it. `label_in` labels the samples from there. A test checks
    that it equals `label_at`.

  P5's cortical folding will cost more; budget a performance pass there.
- **Not in P4** (later phases):
  - P6: foramen magnum, real petrous bones, mastoid air cells, middle and
    inner ear.
  - P7: spine; the airway below −93 mm; facial muscles and fat planes;
    parotids.
  - Teeth have one root each and no pulp.
- **Tests.**
  - Landmarks for every new structure.
  - The skull shell is closed (seeds 0–3).
  - Missing-teeth bits.
  - A 2 mm render of seeds 0 and 1: every structure present, air below
    −300 HU, bone above 500 HU, plausible head size.
  - `#[ignore]`: the same check for 20 seeds (70 s in release).
- **Tuning tool.** `render_slices` also writes an axial montage, four
  planes, skin and bone surface renders (front, left, top) and 2× detail
  slices (`PHANTOM_Z=-30,-60 …` picks the axial levels).

### 13.8 P4 manual check (pending)

1. *Tools → Generate Phantom*, seed 0, Preview. Scroll the axial MPR from the
   vertex to the neck:
   - Vault, then the skull base with the middle and posterior fossae
     separated by the petrous ridges.
   - Orbits with globe, lens, recti and optic nerve.
   - Nasal cavity with septum and turbinates.
   - Black frontal, sphenoid and maxillary sinuses.
   - Bright teeth on both arches, the mandible and the auricles.
2. Sagittal and coronal look like a head: forehead, nose, lips and chin in
   profile; hard palate with a film of air under it; nasopharynx behind the
   choanae.
3. 3D view with External on: a recognisable face (nose, lids, lips, chin,
   ears).
4. ROI list: the new ROIs appear in their colours and lie on the anatomy
   (OpticNrv, Glnd_Lacrimal, Bone_Mandible, Teeth, Cavity_Oral).
   The optic nerves stop just short of the midline: chiasm, optic tracts
   and pituitary come with the sellar region in P6.
5. Roll the dice a few times: faces, jaws and ears vary; some seeds have no
   frontal sinus, some miss teeth. *Restore all* fills the gaps.
6. Load a recipe saved before this change: the status line says it was made
   with anatomy v1, and the footer then reads v2.
7. Bone window, 3D or sagittal: the skull is closed all round, the occiput
   included.
8. Export with SEG and RTSTRUCT: the new ROIs are in both and reopen on the
   CT. The skull shows the sinuses as holes.

### 13.9 P5 (cerebrum)

Plan 59 steps 1–5, plus the rest of the P5 row. `anatomy/brain.rs`;
`ANATOMY_VERSION` is 3. Where it departs from plan 59, see its §8.

- **Tree.** `intracranial` → [`falx`, `brain`]. `brain` →
  [`hippocampus_l/r`, `sulci`, `white_matter`] →
  [`ventricles_lat`, `ventricle_3`, `caudate`, `lentiform`, `thalamus`].
  - The brain is the cavity inset by the CSF layer: a smooth hull, so the
    Brain ROI stays smooth.
  - Everything in the hull that is neither sulcus nor white matter is grey
    matter (the brain's own label).
  - The hippocampi come first: the sulci must not cut them, and under the
    white matter they sank into the grey ribbon.
- **`Field` nodes** (`tree.rs`). A node's value can be computed from its
  parent's value at the same point. That is how the sulci know their depth
  below the brain surface at no extra cost.
  - A field returns its own Lipschitz constant with every value, so a cheap
    bound can stand in for the exact value: the sulci return "deeper than
    every sulcus reaches" with the hull's constant, and deep white matter is
    culled like before.
  - The sulcal CSF and the white matter both need the sulcal value at the
    same point. A per-thread cache of the last point serves both.
- **Folding.**
  - The filler is domain-warped Perlin noise evaluated at the point pushed
    out to the surface along the ray from a fixed centre (plan 59 §3.1 uses
    the hull gradient). The walls then run radially.
  - Landmarks: interhemispheric fissure (stops at a corpus-callosum
    ellipsoid), Sylvian fissure lateral of the insula, central sulcus,
    parieto-occipital and calcarine sulci. Each is a wavy plane cut to a
    region; the filler keeps 4 mm away from them.
  - No folding in the posterior fossa (P6) or among the deep nuclei.
- **Lipschitz.** The analytic bound is a product of worst cases and runs 3–4×
  above any sampled gradient. The culling uses 0.45 of it
  (`FILLER_TIGHTNESS`, measured like `PERLIN_GRADIENT_BOUND`). A test keeps
  the sampled gradient under 0.8 of the bound used (seeds 0–7), and another
  checks on the real cortex that every ball declared uniform is uniform.
- **Performance.** The first P5 brain took 18 s at 1 mm and 103 s for Head
  CT. Now: 11 s and 57 s, under load average 6–7 from other programs:
  - **Perlin** hashes each lattice corner with one mixing round instead of
    four and picks the gradient from a table instead of a 16-way branch:
    324 → 72 ns. This changes every texture; the anatomy version bumps
    anyway.
  - The brain is an inset of the cavity instead of a second evaluation of
    it.
  - **Textures** are evaluated once per tissue at the voxel centre, not at
    every supersample: they vary over centimetres.
  - **Supersampling** through the slab is `floor(2 · slab / pixel)`, at
    least 2. Head CT gets 2 instead of 3.
  - The corpus-callosum ellipsoid is evaluated only near the midline.
- **New ROIs:** `Hippocampus_L/R` (TG-263). SEG export got SNOMED codes for
  them and for the P4 ROIs (optic nerve, lacrimal gland, mandible, tooth,
  oral cavity).
- **New parameters:** `cortex: CortexParams` (gyral period, warp,
  anisotropy, sulcal depth, sulcal half-width at surface and fundus,
  Sylvian depth, central-sulcus shift). The form edits period, depth, width
  and Sylvian depth; cortex thickness and ventricle size were there already.
- **Not in P5:** cerebellum, brainstem, tentorium (P6); the reaction–diffusion
  pattern (plan 59 step 6, optional); presets (P8).

### 13.10 P5 manual check (pending)

1. Preview seed 0, brain window (40/80). Axial from the vertex down:
   - Thin dark sulci at the convexity, a wavy central sulcus near the
     vertex, the falx in the midline.
   - The lateral ventricles' frontal horns and bodies (butterfly), then the
     third ventricle between the thalami.
   - Basal ganglia slightly brighter than the white matter.
   - Sylvian fissures from the lateral surface to the insula; temporal
     horns.
2. Coronal and sagittal: sulci run in from the surface. The posterior fossa
   is still smooth.
3. ROI list: Brain is one smooth outline (no folds in its contour);
   Hippocampus_L/R lie in the medial temporal lobes; Ventricles_Lat
   follows the new shape.
4. Form: change the gyral period, sulcal depth and width. Folds get denser
   or sparser, deeper or shallower, wider or thinner. Ventricle size
   still scales the ventricles.
5. Export SEG: the hippocampi and the P4 ROIs carry their own SNOMED codes
   (attribute view, Segmented Property Type), not "Tissue".
6. Preview time at 1 mm: about 10–15 s.

### 13.11 P6 (skull base and posterior fossa)

`anatomy/fossa.rs`; `ANATOMY_VERSION` is 4.

- **Tree.**
  - `intracranial` → [`falx`, `optic_chiasm`, `optic_tracts`, `pituitary`,
    `brain`].
  - `brain` → [hippocampi, `cisterns` (suprasellar), `tentorium`,
    `infratentorial_csf` → [`cisterna_magna`, `ventricle_4`, `brainstem`,
    `cerebellum` → [`folia`, `cerebellar_wm`]], cerebral sulci, white
    matter].
  - The posterior fossa is one container whose own label is the CSF round
    brainstem and cerebellum. A cerebral point pays for one test, not for
    each structure in it.
- **Skull base.**
  - A pit in the cavity for the pituitary; the sphenoid sinus moved down
    under it.
  - A petrous pyramid (round cone) holding the cochleae (fluid) and the
    middle ears (air).
  - Mastoid air cells: a honeycomb of air between septa that follow the
    zero set of a noise field (`Sdf::noise_sheet`).
  - The air cells keep a bony wall towards the ear canals as well.
  - The optic nerves now end at the chiasm; the optic tracts run round the
    cerebral peduncles.
- **Posterior fossa.**
  - Tentorium: a 2.2 mm shell over the posterior fossa's roof
    (`Sdf::shell`), open round the brainstem.
  - Brainstem: midbrain with peduncles, pons, medulla.
  - Cerebellum: behind the brainstem and attached to it, with the fourth
    ventricle in between and the cisterna magna below.
  - Folia (plan 59 §3.7): concentric lamellae round the fastigium, 3–4.2 mm
    apart, warped, 9 mm deep ± 50 %, plus the horizontal and primary
    fissures. Grey/white split as in the cerebrum (cortex 0.9 mm), which
    gives the arbor vitae.
  - `Pattern` makes the sulcal CSF and white-matter fields generic over
    cerebral folding and folia.
- **Midline.** The interhemispheric fissure and the falx meander up to 8 mm
  (`Sdf::warp_x`). With a flat midline, an exact midsagittal slice lay
  wholly in the falx and showed no brain.
- **New ROIs (TG-263):** `OpticChiasm`, `Pituitary`, `Brainstem`,
  `Cerebellum`, `Cochlea_L/R`. SEG export: SNOMED codes for brainstem,
  cerebellum and pituitary.
- **New parameter:** `cortex.folia_period_mm`, in the form.
- **Performance.** Two more exact speedups:
  - **Clamped evaluation.** `Sdf::eval_clamped(p, c)` returns
    `max(f, −c)` bit for bit (tested), stopping as soon as a part proves
    the point more than `c` deep. Ellipsoids skip Newton when
    `(1 − k) · min r ≥ c`. Every tree node clamps at what its dependants
    need (inset depths, `Field::depth_needed`) plus 24 mm for the
    culling's largest balls.
  - The posterior-fossa container.

  Measured from a quiet machine: **11 s at 1 mm, 60.5 s for Head CT**.
  Under load from other work it was 73–86 s. Head CT is now at its target;
  the neck (P7) will need room, so the next phase should begin with a
  performance look, and a profiler (`perf` is locked on this machine)
  would help.
- **Left for later:** venous sinuses, internal acoustic canals,
  semicircular canals, clinoid processes; the foramen magnum is still
  closed (P7 opens it with the spine).

### 13.12 P6 manual check (pending)

1. Preview seed 0. Midline sagittal, brain window:
   - The midline mixes medial cortex and falx.
   - Corpus callosum region, third ventricle, chiasm above the pituitary in
     the sella, the sphenoid sinus below it.
   - Brainstem (midbrain, pons bulge, medulla), the fourth ventricle behind
     the pons, the cerebellum with its fissures, the cisterna magna below.
2. Axial through the posterior fossa: pons ringed by its cistern, the
   cerebellar hemispheres, the petrous ridges between middle and posterior
   fossae. Bone window: middle ears, cochleae, mastoid honeycomb.
3. Axial and coronal: the tentorium as a thin bright line between occipital
   lobes and cerebellum; the falx meanders.
4. ROI list: OpticChiasm, Pituitary, Brainstem, Cerebellum, Cochlea_L/R in
   place; Brain still includes brainstem and cerebellum.
5. Form: *Cerebellar folia period* changes the lamellae.
6. Export SEG/RTSTRUCT with the new ROIs; reopen on the CT.

### 13.13 P7 step 0: performance pass

Profiled with `perf` (§13.14). Before: 11 s at 1 mm, 60.5 s for Head CT,
with the skin envelope alone a third of the tree's time. Bounding boxes were
the weak point: near the scalp a point lies inside the box of nearly every
part of the envelope (cranium, temples, face bones, jaw, ears), so almost
all of them were evaluated, each with several ellipsoid solves.

- **Bound grids** (`bound_grid.rs`). An expensive shape (cost ≥ 8, see
  `Sdf::cost`) gets a 3 mm grid of its exact values over its box. Its
  lower bound `f(nearest corner) − L · |p − corner|` is far tighter than
  the box distance.
  - `Part::floor` uses it inside the box, so unions and subtractions skip
    more operands.
  - Expensive tree nodes have one too: `label_at`, `label_in` and
    `classify` skip a node where it proves the point outside.
  - Bounds only decide what need not be computed, never a value. Tests: an
    accelerated shape's values equal the plain ones bit for bit (including
    clamped), the grids bound from below, and an accelerated head's labels
    and culling decisions equal an unaccelerated one at 200 000 points.
  - `GridCache` builds one grid per distinct shape, box and spacing: the
    cavity alone is cloned into five places.
  - Cost: 114 grids, about 1 s per anatomy build, a few MB.
- **Smaller fixes:**
  - Clamped evaluation handles smooth subtraction. The envelope ends with
    one (the mouth line), and the whole envelope fell back to unclamped
    evaluation.
  - Smooth unions pick their nearer operand by box distance (cheap); the
    grid is only consulted for the skip.
  - The grid lookup and Perlin's `floor` avoid libm `round`/`floor` calls:
    the baseline x86-64 target has no rounding instruction.
- **Tried and dropped:** a constant-slack bound without the square root
  (more instructions overall: looser bounds cost more evaluations); 2 mm
  grids (no gain); a better Newton start for the ellipsoid (no gain); higher
  cost thresholds (slower).
- **Result:** 1 mm about 6 s; Head CT 50.7 s, from a quiet start. What
  remains is spread out: the SDF interpreter's own overhead (~25 %),
  ellipsoid solves (~17 %), Perlin noise (~12 %), grid lookups.

### 13.14 Profiling

`perf` needs `kernel.perf_event_paranoid ≤ 1`. Build with frame pointers
into a separate target directory, so the normal build stays untouched:

```
CARGO_TARGET_DIR=<scratch>/target-prof RUSTFLAGS="-C force-frame-pointers=yes" \
CARGO_PROFILE_RELEASE_DEBUG=line-tables-only \
cargo build --release -p phantom --example render_slices
perf record -e instructions --call-graph fp -c 2000000 \
  <scratch>/target-prof/release/examples/render_slices 0 1 <out>
perf report --no-children --sort symbol --stdio -g none
```

- **Compare instruction counts** (`perf stat -e instructions`), not wall or
  CPU time. Instruction counts repeat to within 0.01 %; wall and CPU time
  swung by 50 % with other load on the desktop (browser video decoding,
  the editor).
- DWARF call graphs came back empty here; frame pointers work.
- Callers inside inlined leaf code are attributed poorly. Per-symbol self
  time is reliable.
- For attribution per structure, temporarily count `Built::value` calls per
  node id during a render.

### 13.15 P7 (neck)

`anatomy/neck.rs`; `ANATOMY_VERSION` is 5.

- **Levels** (average head, mm from the AC–PC midpoint): foramen magnum
  −64, atlas −79, axis body −103, then one level every 18.5 mm down to C7
  at −196. T1–T3 follow, but only the levels the field of view reaches are
  built, so no vertebra ROI is ever empty (seed default −190 mm: C1–C7). The
  spine follows a lordotic curve (`spine_y`), the canal runs behind it
  (`canal_y`). Hyoid at C3, thyroid cartilage C4–C5, cricoid C6, where the
  oesophagus and the trachea begin.
- **Tree.**
  - `external` → [`nasal_cavity`, `pharynx` (oro- and laryngopharynx,
    valleculae, piriform sinuses), …]: air carves like the nasal cavity.
  - `soft_tissue` → [`spinal_canal` → `spinal_cord`, `intracranial`,
    vessels, `teeth`, `skull`, `mandible`, `oral_cavity`, hyoid, larynx,
    trachea, constrictors, oesophagus, thyroid, parotids, submandibular
    glands, C1 … C7, `discs`, muscles, `neck_fat`].
  - The canal comes before the intracranial cavity and is cut at −64 mm:
    below that it wins, so the cord continues the medulla and the canal
    cuts the foramen magnum through the occipital bone.
  - The vessels come before the skull: the internal carotids cut the
    carotid canals, the jugular veins the jugular foramina, the vertebral
    arteries their transverse foramina (also cut into the bone).
- **Fat by default.** Below −58 mm and behind the lips, whatever no
  structure claims is fat (`neck_fat`, the last sibling). The fat planes
  between muscles, the parapharyngeal and buccal fat and the posterior
  triangle come from that, not from shapes of their own.
- **Muscles.** Sternocleidomastoid (two bundles, a flat band), trapezius,
  splenius/semispinalis capitis over semispinalis cervicis/multifidus with
  a fat plane between them and the nuchal ligament in the midline, levator
  scapulae, anterior and middle scalenes, longus colli/capitis, masseter,
  pterygoids, soft palate, floor of the mouth with the digastrics, strap
  muscles.
  - The trapezius and the extensors are layers at a depth under the soft
    tissue's surface (`Layer`, a `Field`): they reuse the value the tree
    already has and do not evaluate the skin again.
- **Spine.** C1: ring round dens and canal, lateral masses under the new
  occipital condyles, transverse processes with foramina, posterior
  tubercle. C2: body, dens, facets, bifid spinous process. C3–C7: body,
  neural arch, articular pillars, transverse processes with foramina,
  spinous processes growing to C7. Cortex 1.3 mm over marrow; the discs are
  one node.
- **Larynx.** Thyroid cartilage (two laminae with horns), cricoid (a signet
  ring), arytenoids, epiglottis (a curved leaf; the pharynx air is cut
  round it), laryngeal air (vestibule, glottis, subglottis), paraglottic
  fat. The `Larynx` ROI includes its airway.
- **New tissues.** `FattyGland` (parotid, 15 HU) and `Thyroid` (100 HU,
  bright from its iodine). Tissues are only ever appended: a saved HU table
  is a positional array, and a shorter one now loads with defaults for the
  missing tissues (test).
- **New ROIs.**
  - TG-263: `SpinalCanal`, `SpinalCord`, `Larynx`, `Trachea`,
    `Esophagus`, `Musc_Constrict`, `Glnd_Thyroid`, `Parotid_L/R`,
    `Glnd_Submand_L/R`, `A_Carotid_L/R` (common, internal and external
    carotid as one ROI per side), `Bone_Hyoid`.
  - Not marked TG-263 (names not verified): `Vertebra_C1` … `Vertebra_C7`
    (`_T1` … with a lower field of view), `V_Jugular_L/R`,
    `A_Vertebral_L/R`.
  - SEG export: SNOMED codes for all of them except the spinal canal and
    the constrictors. The vertebra codes (C1 14806007 … T3 1626008) are
    from memory of DICOM CID 7151; check them against the standard before
    relying on them.
  - RTSTRUCT export: every RT ROI Observation now carries the same codes
    (PS3.3 C.8.8.8): Segmented Property Category (0062,0003) and RT ROI
    Identification Code (3006,0086) with the laterality modifier
    (0062,0011) inside it. CID 9580 names the groups: anatomy as in the SEG
    (category "Anatomical Structure", CID 7150); the External as category
    DCM 130405 "External Body Model" with DCM 130067 "Patient Anatomy
    Model" (CID 9507). One table for both exporters
    (`phantom_export/codes.rs`); a test checks the codes in the written
    RTSTRUCT.
- **New parameters:** `thyroid_scale`, `parotid_scale`, `jugular_ratio`
  (right over left; the right vein is usually the larger), and
  `neck_radius_mm` now 52–62 mm (it no longer depends on the field of view:
  the neck column runs to −340 mm whatever the cut). Since anatomy v6:
  48 mm by default, drawn 44–52, form 42–66; the neck's soft tissue and
  viscera scale with it (`Girth` in `neck.rs`: x/y about the spine axis by
  `r / 57`, fully from the hyoid down, fading to none at −85 mm; bones,
  canal and vertebral arteries keep their size). A submental web joins the
  chin to the scaled neck front; the laryngeal air is part of the larynx
  outline and the glottis overlaps the vestibule, so the airway stays one
  passage at every girth (`the_neck_keeps_its_layout_at_every_girth`).
- **Performance.** The neck has many boundaries inside the soft tissue,
  which exposed two leaks:
  - `label_in` and `Ball::value_at` evaluated nodes unclamped. In the neck
    the innermost node with its own shape is the whole skin envelope, so
    every supersample solved the head's envelope in full. They now use the
    clamped value, as `label_at` always did (same value bit for bit where
    it matters).
  - A smooth union whose operands' boxes both contain the point evaluated
    the first one first: in the envelope that is the whole head chain, for
    a point deep in the neck column. It now takes the one with the lower
    grid bound first (`Part::nearer`; `smin` is symmetric, so no value
    changes).
  - `Field::outside` lets a field rule a point out before its parent's
    value is computed (the layers' regions).

  Seed 0 at 1 mm: 236 G instructions before P7, 249 G with the neck
  (+5 %). Head CT (512² × 461) renders in 50 s under load average 9–10,
  as fast as before P7 on a quiet machine.
- **Not in P7:** lymph nodes, platysma, the posterior digastric and the
  styloid muscles, uncovertebral joints, ribs at T1–T3, clavicles and
  shoulders.

### 13.16 P7 manual check (pending)

1. Preview seed 0. Midline sagittal, soft-tissue window (W 400, L 40):
   - Clivus above the dens, the atlas's anterior arch in front of it, the
     cord running from the medulla through the foramen magnum down the
     canal, behind the vertebral bodies and discs.
   - Airway from the nasopharynx past the soft palate and the epiglottis
     into the larynx and the trachea; the oesophagus behind the trachea
     from the cricoid down.
   - Spinous processes growing to C7, the nuchal ligament behind them.
2. Axial from the skull base down:
   - C1 ring with the dens, the vertebral arteries in their transverse
     foramina; parotids (darker than muscle) behind the rami; fat beside
     the pharynx.
   - Hyoid with its horns at C3; the V of the thyroid cartilage at C4–C5
     with the laryngeal air, piriform sinuses beside it; the cricoid ring
     at C6.
   - Thyroid lobes (brighter than muscle) beside the trachea; carotids and
     jugular veins in fat lateral to them; SCM, strap muscles, scalenes,
     levator and the posterior muscles with fat planes between them.
3. Bone window, coronal and 3D: a closed skull except the foramina, the
   cervical spine under the condyles, transverse processes with foramina.
4. ROI list: the new ROIs above in place; `Vertebra_C1` … `C7` only (no
   T levels at the default field of view). Set *Lowest slice* to −250:
   T1 and T2 appear.
5. Form: *Thyroid*, *Parotids* and *Jugular veins, right / left* change
   their structures; *Neck radius* widens the neck.
6. Export SEG and RTSTRUCT: the new ROIs are there and reopen on the CT;
   SEG segments carry their SNOMED codes. In the RTSTRUCT's attribute
   view, each RT ROI Observations item has a Segmented Property Category
   and an RT ROI Identification Code Sequence (Parotid_L: 45289007 with a
   Left modifier; External: DCM 130067).
7. Load a recipe saved before P7: notice about anatomy v4, then v5.
8. Preview time at 1 mm and Head CT render time (see the status line).

### 13.17 P9 step 9.1 (UIDs per phantom)

- `ExportUids::new` derives from two keys. The *phantom* key is
  `sha256("phantom" ‖ anatomy fingerprint ‖ patient ID)`, where
  `PhantomRecipe::anatomy_fingerprint` hashes `PhantomParams` only (seed,
  anatomy version, metastases, …). Study and frame of reference come from it.
  The *series* key is `sha256(phantom key ‖ recipe fingerprint ‖
  signed_pixels ‖ flag_xor_holes ‖ salt)`. Every series, SOP instance and
  auxiliary UID (`other(role)`, e.g. the SEG dimension UID) comes from it.
- "Patient fixed per phantom" needs no UID: patient name and ID are export
  settings that default to `PHANTOM^SEED_<n>` / `PH-<n>`. The patient ID is
  part of the phantom key, so a different patient never shares a study.
- The recipe name still stays out of every key, so renaming changes no UID.
- Until 9.2 the recipe grid and CT settings stand in for the export grid.
  They are in the recipe fingerprint, so they already change the series. 9.2
  adds the export grid preset to the series key, and 9.4/9.5 add the profile
  and geometry.
- An anatomy upgrade (§4.4 `version`) changes the anatomy fingerprint, which
  gives a new study. That is intended, because it is a different head.
- Test: `exports_of_one_phantom_share_study_and_frame_of_reference`.

### 13.18 P9 step 9.2 (export grid, axial)

- The recipe's `GridPreset` is now the internal grid only: *Preview* (1 mm)
  and *Quick* (2 mm). The *Head CT*/*Thick* presets from §13 have moved to
  `ExportGrid` in `PhantomExportSettings`: *Internal grid* (the default,
  which is what an export did before) and 512² × 0.625/1/2/3/5 mm.
- `ExportGrid::grid(internal, bounds)` centres the field of view on the
  head in-plane, as `ct_grid` did. It starts at the internal grid's first
  plane and covers the internal grid's z range. The two internal presets
  share that first plane (`Grid::iso` starts at the bounds' minimum).
- `slices_on_internal_planes(internal_mm)` holds when the slice spacing is a
  whole multiple of the internal spacing. The form warns next to *Image
  grid* when it does not. That includes 0.625 mm on 1 mm and 1 mm on 2 mm,
  not only 3 mm on 2 mm.
- **Old recipes.** `PhantomRecipe::from_json` returns
  `(recipe, Option<ExportGrid>)`. A saved `"grid": "HeadCt"` / `"Thick"` is
  rewritten to `Preview` before parsing and comes back as `Ct0625` / `Ct5`.
  The form then sets it as the export grid and says so in the load status.
- The export grid is part of the series UID key (§13.17).
- The series descriptions do not name the grid yet. That is step 9.3.
- Tests: `export_slices_lie_on_internal_planes_when_aligned` and
  `grid_presets_cover_the_head` (model),
  `old_scanner_grids_load_as_preview_plus_export_preset`,
  `export_uses_the_export_grid`. `export_renders_on_the_export_grid` is the
  end-to-end version: 5 mm export of a 1 mm phantom to a folder, reading
  back the IPPs. It is `#[ignore]` because it takes ~75 s in a debug build.

### 13.19 P9 9.1–9.2 manual check (pending)

`cargo run`, no dataset needed:

1. *Tools → Generate Phantom…*. *Internal grid* offers only Preview and
   Quick. *Export DICOM* has an *Image grid* combo whose default is
   "Internal grid (1 mm isotropic)".
2. Pick *512² × 3 mm* with internal Preview: a ⚠ warning appears. Switch the
   internal grid to Quick: the warning stays. Pick *512² × 2 mm*: it goes
   away. Pick *512² × 5 mm* with Preview: no warning.
3. Export *512² × 5 mm* to the folder connection. In the tree, the CT has
   512 × 512 slices, SliceThickness 5. It opens in MPR, and the SEG and
   RTSTRUCT overlay it.
4. Export again with *Internal grid*. The tree shows **one** study with two
   CT series (plus their SEG/RTSTRUCT series).
5. Load a recipe saved with *Head CT* or *Thick*. The status says its grid
   became the export image grid, the internal grid shows Preview, and
   *Image grid* shows 0.625 mm or 5 mm.

### 13.20 P9 step 9.3 (Source Series Information, descriptions)

- **Series descriptions** are `<title> <suffix>`. The suffix names the
  modality, the profile and the grid's slice thickness:
  `Phantom seed 7 CT 5 mm`, `… SEG 5 mm`, `… RTSS BRTO 5 mm`. The
  thickness comes from the rendered grid (`CtSeries::grid_label`), so it
  cannot disagree with `SliceThickness`. `Header::series_description` cuts a
  long title, never the suffix. The form's name limit is now 40 characters
  (was 48), so typical suffixes fit with the name intact. The RTSTRUCT's
  Structure Set Name is the same text. Tilt and HDSS join the suffix in
  9.4–9.6.
- **Source Series Information Sequence (3006,004C)** in the BRTO export: one
  item for the CT series (Modality, Series Date, Series Time, Series
  Description, Series Number, Series Instance UID), taken from the same
  values the CT slices carry. `rtstruct::build` now returns `Result`. An
  empty value fails it (`source_series_item`), and `run_export` reports
  that as a failed export.
- Tests: `rtstruct_source_series_matches_the_ct`,
  `rtstruct::tests::source_series_needs_every_value`, and the new texts in
  `the_recipe_name_describes_the_export`, including a 70-character name.

Manual check (adds to §13.19):

6. Export with the RT Structure Set to the folder connection. The tree
   shows `… CT 5 mm`, `… SEG 5 mm` and `… RTSS BRTO 5 mm` (or `1 mm` on the
   internal grid). The RTSTRUCT's attributes have a Source Series
   Information Sequence whose Series Instance UID and description match
   the CT's.
7. The name field accepts at most 40 characters.

### 13.21 P9 step 9.4 (render_labels, HDSS)

- **`phantom::render_labels(&Anatomy, &Grid, progress)`** runs the CT
  voxeliser with a `with_hu: false` flag. Labels come from the same
  `classify` / `label_in` / `uniform_label` calls, so they are the full
  render's by construction. Only the supersampling, textures, PSF and noise
  are skipped. Test: `render_labels_equals_the_full_render` (4 mm iso, a
  thick-slab grid, an oblique grid).
- **Setting.** `PhantomExportSettings::rtstruct_profile`
  (`StructureSetProfile::Brto` default / `Hdss`). The form has a *RT
  Structure Set: BRTO / HDSS* row with "contours every N mm". The profile
  is part of the series UID key.
- **Export.** HDSS renders the internal labels after the CT render
  (progress "Internal labels") and traces the contours from them on the
  internal grid's planes. SEG and BRTO keep using the export render's
  labels. Export masks are not computed when only an HDSS RTSTRUCT needs
  structures.
- **Encoding** (`rtstruct::Planes::{Ct, Internal(&Grid)}`):
  - every ROI Contour item gets the same SPPC item: Pixel Spacing,
    Spacing Between Slices, IOP, IPP of voxel 0, Number of Frames, Rows,
    Columns;
  - contours have no Contour Image Sequence;
  - the Referenced Frame of Reference Sequence still lists every CT image;
  - Source Series Information as in 9.3;
  - the description is `… RTSS HDSS 1 mm`, from the internal slice
    thickness.
- **Every ROI, both profiles.** The ROI list now comes from the structures
  with `roi: true`, not from the masks. An ROI with no voxel on the contour
  grid keeps its Structure Set ROI, ROI Contour and observation items,
  without a Contour Sequence. The viewer skips such an ROI with a `warn!`.
- Tests: `hdss_contours_lie_on_the_internal_planes` uses a 4 mm × 10 mm
  CT on a 2 mm internal grid, so the ratio of 5 stays cheap (~4 s). It
  checks the SPPC values, that no image references are written, that every
  CT image is still referenced, the per-voxel round trip on the internal
  grid, five planes per CT slice and every CT slice centre being a plane.
  Also `an_empty_roi_keeps_its_items`, and the HDSS variant in the UID
  test. The per-voxel check of the BRTO round trip moved into
  `assert_contours_match`, which both tests use.

Manual check (adds to §13.19):

8. With *RT Structure Set: HDSS*, internal Preview and *512² × 5 mm*,
   export to the folder connection. The tree shows `… CT 5 mm`,
   `… SEG 5 mm` and `… RTSS HDSS 1 mm`. Open the CT and load the HDSS
   RTSTRUCT. Its contours appear between the CT slices too: scroll the
   sagittal view, which should show 1 mm steps, not 5 mm. They match the
   preview tab's structures.
9. Load the BRTO RTSTRUCT of a 5 mm export on the same CT. Its contours
   step in 5 mm in the sagittal view.
10. Status line: the export reports "Internal labels" briefly, and the
    whole export takes about as long as a BRTO export.

### 13.22 P9 step 9.5 (tilted export)

- **Settings.** `PhantomExportSettings::geometry` (`ExportGeometry::Axial`
  default / `Tilted`) and `tilt_deg: [L–R, A–P, S–I]` (default
  `[15, 0, 0]`, kept while *Axial* is selected). `tilt_rotation` builds
  `Rz(S–I) · Ry(A–P) · Rx(L–R)` once per export (§8: no per-sample
  trigonometry). All-zero angles count as axial. The form has a *Geometry:
  Axial / Tilted* row with the three angles (±90°).
- **Grid.** `ExportGrid::grid(internal, bounds, rotation)` turns the axial
  export grid about the head's centre. Along each axis of the turned stack
  it covers the head's bounding-box corners at the axial grid's spacing. A
  512² preset keeps its matrix and 250 mm field of view, centred, so a
  large angle can cut off part of the head, as on a scanner; the form's
  tooltip says so. The internal-grid preset grows to cover the head.
- **Headers.** IOP is oblique and the slices stack along their normal, as
  `CtSeries` already did for any `Grid::direction`. **`GantryDetectorTilt`
  is now always 0.** It used to be derived from the plane normal, which
  claims a gantry tilt for an orthogonal rotated stack, and readers that
  correct for the tag would shear it. 9.6 sets it for sheared stacks only.
- **Descriptions.** `CtSeries::grid_label` appends the geometry: `CT 5 mm
  tilt 15°`, or `tilt 10°/-5°/0°` when more than L–R is set. CT, SEG and
  BRTO carry it. HDSS keeps `RTSS HDSS 1 mm`: its planes are the internal
  grid's and stay axial.
- **No alignment warning when tilted.** A tilted stack crosses the internal
  planes on purpose.
- **UIDs.** The angles join the series key only when the geometry is
  tilted, so edited but unused angles change nothing.
- Tests: `tilted_grids_turn_and_cover_the_head`,
  `the_geometry_names_the_series` (model) and `a_tilted_export_round_trips`.
  The round trip runs a 4 mm grid tilted 15°/−5°/10° through the folder
  backend and series loader, checks the geometry and a voxel, checks
  `GantryDetectorTilt` 0, checks the BRTO contours per voxel in the oblique
  planes, and checks the HDSS planes stay axial and match the internal
  labels per voxel. Also the tilted and unused-angles variants in the UID
  test.

Manual check (adds to §13.19):

11. *Geometry: Tilted*, L–R 15°, *512² × 2 mm*, BRTO and SEG, to the
    folder connection. The series are `… CT 2 mm tilt 15°`, `… SEG 2 mm
    tilt 15°` and `… RTSS BRTO 2 mm tilt 15°`. The CT opens in MPR with
    oblique orientation labels, the head looks undistorted in all three
    planes, and SEG and RTSTRUCT overlay it.
12. The same with HDSS: `… RTSS HDSS 1 mm`. Its contours lie axially and
    match the head on the tilted CT.
13. Try 10°/−20°/30°. The orientation labels follow, and nothing is
    sheared.

**SEG off by default** (after 9.5). `PhantomExportSettings::include_seg`
now defaults to `false`. The RT Structure Set stays on by default. The
manual checks above that expect a `… SEG …` series need *Also write:
Segmentation (SEG)* ticked first.

### 13.23 P9 step 9.6 (shear, sheared export)

- **Risk check first.** The series loader does **not** handle a sheared
  stack. `ImageVolume` has only origin, spacing and IOP. The MPR build sorts
  by IPP·normal and places slice `k` at `k · SpacingBetweenSlices` along the
  normal, which drops each slice's in-plane offset. A sheared export
  therefore shows sheared anatomy in sagittal and coronal views, and
  structures drift off it with height. As §7.4 planned, the round-trip test
  checks geometry per instance, and the viewer fix is
  `plan-62-sheared-stacks.md` (proposal: de-shear at load).
- **`Grid::shear: [f64; 2]`.** The in-plane offset per slice in mm, along
  the row and column axes; `#[serde(default)]`. `voxel_to_world` /
  `world_to_voxel` apply it. `slice_step()` gives the patient-space step,
  and `is_sheared()` is true when the shear is non-zero. `is_axis_aligned()`
  now also requires no shear. `spacing[2]` stays the plane distance, and the
  slab stays along the normal (the sampler's `extent.z`). `content_hash`
  includes the shear only when it is non-zero, so orthogonal grids hash and
  render exactly as before (the determinism tests are unchanged).
- **Sampler.** `center()` applies the shear. The culling ball of a box
  widens by `(nk − 1)·|shear|` in-plane, since a sheared box is a
  parallelepiped. Test: `sheared_grids_render_and_cull_correctly` (brick
  culling equals the label at every centre, `render_labels` equals the full
  render) and `sheared_slices_step_along_the_table` (grid).
- **Geometry.** `ExportGeometry::Sheared` with `gantry_tilt_deg` (default
  15°, form range ±30°). `PhantomExportSettings::turn()` returns a
  `Turn { rotation, feed }`. *Tilted* uses feed = normal, *Sheared* uses
  `Rx(tilt)` with feed = S–I. `ExportGrid::grid(…, Option<&Turn>)` is one
  function, `turned()`, for both. It places points by `(u, v, t)` (in-plane
  offset from the feed line, distance along the feed), covers the head's
  corners in those coordinates, sets `dz = feed·cos(tilt)` and
  `shear = feed·(f·row, f·col)`. The shear is exactly zero for *Tilted*.
  The table feed is the preset's slice spacing (5 mm for *512² × 5 mm*).
- **Headers.** IPP from `voxel_to_world`, so it steps along S–I. IOP is
  tilted. `GantryDetectorTilt` is the tilt for *Sheared* and 0 otherwise
  (`gantry_tilt()`). `SliceThickness` is the slab. `SpacingBetweenSlices`
  is the plane distance `feed·cos(tilt)`, consistent with SliceLocation =
  IPP·normal. SEG frame positions also come from `voxel_to_world`. The
  descriptions read `… CT 5 mm gantry tilt 15°`.
- **UIDs.** `geometry_key()` replaces the 9.5 tilt term. It is empty when
  axial and otherwise names the angles in use, so deterministic UIDs of a
  9.5 tilted export differ from before this step (never released).
- Tests: `sheared_grids_step_along_the_table` (model) and
  `a_sheared_export_keeps_its_geometry_per_instance`. The latter checks per
  slice the IPP against the grid, IPP steps of exactly (0, 0, feed), IOP,
  `GantryDetectorTilt`, SliceThickness, SpacingBetweenSlices, SliceLocation
  and one pixel, then the BRTO contours per voxel in the sheared planes.
  Also the sheared variant in the UID test.

Manual check (adds to §13.19). The viewer shows the sheared stack wrongly
until plan 62, so check the files, not the MPR:

14. *Geometry: Sheared (gantry tilt)* 15°, *512² × 5 mm*, to the folder
    connection. The series is `… CT 5 mm gantry tilt 15°`. In the attribute
    view of two neighbouring slices, the IPP differs only in z (by 5), IOP
    is `1\0\0\0\0.9659…\0.2588…`, GantryDetectorTilt is 15 and
    SpacingBetweenSlices is 4.8296.
15. Opening it in MPR shows the head sheared in the sagittal view. That is
    the known loader limitation (plan 62), not an export bug.
16. Optional: load it in an external viewer that corrects gantry tilt
    (3D Slicer, or dcm2niix). The head should come out undistorted.
