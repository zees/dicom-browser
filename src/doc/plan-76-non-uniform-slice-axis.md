# Plan 76 — Non-uniform slice axis: slice positions from the IPP, never interpolated

Status: **implemented** (see §7 for what differs from the steps below).

## Goal

Every acquired image is shown at its own `ImagePositionPatient`, with its own
pixels, whatever the spacing between it and its neighbours. Reformats show
the stack as it was acquired. Interpolation is a display option, never a change
to the data. A header spacing that disagrees with the positions is reported,
not used.

This is a verification tool. For an IHE-RO BRTO structure set every contour
must lie on its referenced image, and the user checks that in raw contour mode
with pixel interpolation off. That check only means something if the image is
the acquired instance at its true position. A resampled image (a blend of two
acquired slices) or a slice drawn at the wrong position defeats it.

Out of scope: gantry-tilt shear (plan-62), radial series (already routed away
from MPR), multi-orientation localizers.

## 1. Problem

`ImageVolume` is a uniform grid: slot `z` sits at `origin + z · dz · normal`,
with one `dz` for the whole volume (`spacing.0`). `dz` comes from the first
decoded instance's `SpacingBetweenSlices` or `SliceThickness`
(`series_worker.rs:156`).

`slice_lattice` (`plan_slice_lattice`) repairs one deviation from that: a
uniform grid with missing instances. It inserts blank slots and takes `dz` from
the positions. Any other spacing fails its fit and falls back to consecutive
stacking at the header `dz`.

Example: a head-and-neck CT (local dataset, 87 slices) acquired in three zones:

| Slices | Z (mm) | Step | SliceThickness |
| --- | --- | --- | --- |
| 0–10 | −931.5 … −881.3 | ~5 mm | 5 |
| 10–53 | −881.3 … −752.1 | ~3 mm | 3 |
| 53–86 | −752.1 … −587.1 | ~5 mm (4.8/5.2 alternating) | 5 |

The lattice fit fails (no common step within 20 %), so the volume is stacked at
3 or 5 mm, whichever instance was decoded first. The real extent is 344.4 mm;
the volume is 258 or 430 mm. Slice 30 (true Z −821.0) is placed 20 or 40 mm
off. Consequences:

- coronal and sagittal views are squashed or stretched;
- RTSTRUCT, RTDOSE, registration and marker overlays land on the wrong
  anatomy;
- raw contour mode selects contours by a ±dz/2 slab around `cursor.z · dz`
  (`structure_cache/raw_contour.rs:16`), so correctly encoded BRTO contours
  appear on the wrong images, or on none. The display looks plausible and is
  wrong, which is the worst outcome for this tool.

A second, related defect: a *complete uniform* stack also takes `dz` from the
header, not from the IPPs (test `complete_stack_keeps_its_metadata_spacing`
asserts exactly this). A wrong header distorts the volume the same way.

## 2. Options

**A. Resample onto a uniform grid at load.** Interpolate between acquired
slices onto the finest step. No consumer changes. **Rejected**: the native
plane then shows interpolated pixels where acquired ones belong, which breaks
the BRTO check described above. It also contradicts the rule that only
`SliceOrigin::Instance` names a real instance.

**B. Non-uniform slice axis in `ImageVolume` (chosen).** One Z slot per
acquired instance (plus blank slots for true lattice gaps, as today). Each slot
carries its own position. Every consumer converts through one central API.

Plan-62 rejected the equivalent of B for shear because it touches dozens of
call sites. That cost is the same here. It is accepted because the requirement
differs: for verification, the acquired data must be shown as acquired. Once
B exists, plan-62 should be revisited, since the same per-slot geometry can
carry an in-plane offset (§3.1).

## 3. Design

### 3.1 `VolumeGeometry` replaces `spacing`

```rust
pub struct VolumeGeometry {
    row_mm: f32,
    col_mm: f32,
    slices: SliceAxis,
}

enum SliceAxis {
    /// Slot z at offset z · step_mm along the normal.
    Uniform { step_mm: f32 },
    /// Offset of each slot along the normal, relative to slot 0,
    /// strictly increasing, measured from the IPPs.
    Positions(Vec<f32>),
}

impl VolumeGeometry {
    pub fn row_mm(&self) -> f32;
    pub fn col_mm(&self) -> f32;
    /// Fractional slot -> offset (mm) along the normal; linear between slots.
    pub fn slot_to_mm(&self, z: f32) -> f32;
    /// Offset (mm) -> fractional slot; inverse of `slot_to_mm`.
    pub fn mm_to_slot(&self, mm: f32) -> f32;
    /// Nearest slot to an offset, with its distance — for "which image is this".
    pub fn nearest_slot(&self, mm: f32) -> (usize, f32);
    /// Extent of slot z along the normal: halfway to each neighbour.
    pub fn slot_bounds_mm(&self, z: usize) -> (f32, f32);
    /// `Some` only for a uniform axis.
    pub fn uniform_step_mm(&self) -> Option<f32>;
}
```

Rules:

- **No escape hatch.** No `as_tuple()`, no `dz()`. Code that needs a single
  step calls `uniform_step_mm()` and must handle `None` (handle the
  non-uniform case properly, or refuse with a visible reason). The one
  exception is `finest_step_mm()`, a resolution/tolerance hint for grids that
  are built in patient mm anyway (SDF meshing). It's never used for
  positioning (§3.6).
- `ImageVolume` also gets `voxel_to_patient` / `patient_to_voxel` methods.
  They replace `ui/mpr_viewer/geometry.rs:49/73`, the duplicate in
  `bev.rs:223` and the inline `origin + z·dz·normal` in
  `slice_extraction/base_swap.rs` and `slice_extraction/registration.rs`.
- Shear (plan-62) would turn `Positions(Vec<f32>)` into per-slot origins
  `Vec<[f32; 3]>`. Not part of this plan, but keep the API position-based
  (`slot_to_patient`) so that change stays internal.

### 3.2 Building the axis

In `ImageVolume::build`, after sorting by `IPP · normal`:

1. Compute offsets as `slice_lattice` does today.
2. If they fit a uniform lattice (with or without gaps), use
   `Uniform { step_mm }` with the **measured** step, plus `slice_source` for gaps
   as today.
3. Otherwise, if the stack is single-orientation and strictly increasing, use
   `Positions(offsets)`, one slot per frame, no blank slots.
4. Otherwise (no IPPs, duplicates, mixed orientation), keep consecutive
   stacking at the header spacing, as today, and log it.
5. Compare the measured step with `SpacingBetweenSlices` / `SliceThickness`.
   On disagreement (beyond the jitter tolerance), add a series warning
   ("header spacing 5 mm, positions say 3 mm / 5 mm"). Report it in the viewer
   as well as in the log. A verification tool must surface such inconsistencies.

`slice_lattice.rs` stays the detector. It gains a second result kind
("ordered, non-uniform") next to "lattice" and "reject".

### 3.3 Display

- **Native (axial) plane:** the slot's acquired pixels, positioned with
  `slot_to_mm`. Scrolling steps one slot. Nothing is interpolated along the
  normal on this plane.
- **Reformats are built on a fine display raster** (decided, §6.1). For a
  non-uniform axis, slice extraction produces the coronal/sagittal image with
  rows at a fixed display step along the normal (0.5 mm, or finer when the
  finest slot step is below ~2 mm). That gives a uniform-row image, so
  `plane_phys_size`, `slice_image_rect_mm` and the overlays work unchanged. A
  uniform axis keeps today's one-row-per-slot image.
- **Interpolation off:** each raster row copies the slot whose
  `slot_bounds_mm` contain it, so pixel values are repeated, never mixed. Each
  slot appears as a band of its acquired thickness, with edges within half a
  raster step.
- **Interpolation on:** each raster row is a linear blend of the two slots
  around it, weighted by true mm distance.
- The texture filter follows the user setting as today. egui's
  `TextureOptions` applies to both axes, so there is no per-axis filter, and
  none is needed. With interpolation off it is NEAREST on both axes: bands
  stay sharp and in-plane pixels stay as acquired. With interpolation on it is
  LINEAR. The raster rows are then already a linear ramp in mm, and the GPU's
  second linear pass between rows 0.5 mm apart reproduces that ramp. It only
  softens each slot position within one raster step.
- Cursor and crosshair: mm ↔ slot via the geometry, never `× dz`.
- Viewer status line: "non-uniform slice spacing: 3.0–5.0 mm (87 slices)".

### 3.4 BRTO reference check (raw contour mode)

`ContourSamplingMetadata.referenced_sop_instance_uid`
(`model/structures.rs:69`, one entry per contour in
`ContourGeometry.contour_sampling`) is parsed but read nowhere in `src/ui`. In raw mode:

The check applies **only to referenced contours**: those with a
`referenced_sop_instance_uid` whose effective sampling geometry is
`SamplingGeometrySource::ReferencedImage`. For those:

- On the native plane, show the contour on the slot whose `slice_sop_uids`
  entry equals its referenced SOP instance, not by slab distance.
- Flag a contour whose plane does not lie on its referenced image: distance
  from the image's IPP plane above 0.01 mm (the IHE-RO BRTO tolerance),
  or a reference to an instance not in the series. List these per ROI in the
  ROI pane and mark them in the viewport.

Contours without a reference are **not** an error and are **not** snapped to a
slot. That covers HDSS ROIs (§3.6) and older non-BRTO exports. They keep
today's slab capture, with the slab computed per slot (§3.6). A missing
reference is only flagged if the user explicitly asks for a BRTO conformance
check (e.g. a toggle in the ROI pane), never by default.

### 3.5 Consumers that need a uniform grid

Marching cubes / SDF meshing (`structure_mesh/`, `three_d/mesher.rs`,
`three_d/iso.rs`, `isodose.rs`), SEG mask resampling (`model/seg_mask.rs`), DVH
and conformity (`dvh.rs`, `conformity.rs`), defacing (`model/deface.rs`,
`ui/mpr_viewer/deface.rs`), structure mask cache, MLC pane mask grid.

For each, decide one of:

- **Derived uniform grid:** the consumer builds its *own* uniform grid in
  patient mm (most already do: SDF grids, dose grid, mask grids) and samples
  the CT through `patient_to_voxel`. That's legitimate, because the result is a
  derived quantity, not a displayed acquired image.
- **Per-slot weights:** DVH/volume use `slot_bounds_mm` thickness per slot.
- **Refuse:** disabled with a visible reason until migrated (§4 step 1).

RT Dose: `GridFrameOffsetVector` may legally be non-uniform. The dose loader
builds an `ImageVolume` too, so it gets the same axis treatment. Until then,
detect a non-uniform offset vector and warn.

### 3.6 HDSS (Source Pixel Planes) structure sets

An HDSS ROI has no referenced images. It brings its own pixel space in
`SourcePixelPlanesCharacteristicsSequence` (3006,004A): IOP, IPP, pixel
spacing and slice spacing, parsed into `SamplingGeometry { source:
SourcePixelPlanes, .. }` (`rtstruct_worker.rs:945`). Its contour planes are
arbitrarily spaced and oriented relative to the image. A tilted stack, a stack
denser than the image, or one sparser than it are all legal. Nothing in this
plan may assume that a contour belongs to an image slot.

**Where HDSS touches the image Z axis today.** HDSS never uses slot identity.
It uses the image `dz` only as a number, in three places:

| Use | Code | Role of image `dz` |
| --- | --- | --- |
| Raw-mode axial slab | `axial_capture_tolerance_mm` (`structure_cache/raw_contour.rs:16`) | `Auto`: ½·min(dz, contour plane gap); `SliceSpacing`: ½·dz |
| Displayed plane position | `overlay_draw.rs:95` `cursor.z · dz` | where the slab and the oblique mesh cut are centred |
| SDF mesh | `build_sdf_with_budget` (`structure_mesh/sdf_contour.rs:26`) | resolution hint (`dz·0.5` grid step, margin) and plane-grouping tolerance `0.25·min(dz, contour gap)` |

The SDF grid itself is built in patient mm in the ROI's own (possibly tilted)
stack frame (`derive_stack_frame`), and the coronal/sagittal raw-mode ribs and
ladders come from contour-plane intersections. Neither depends on image slot
positions.

**Migration rules for these three uses:**

1. **Plane position:** `geometry.slot_to_mm(cursor.z)`. Exact for both axis
   kinds; identical to `cursor.z · dz` on a uniform axis.
2. **Slab half-width becomes per slot.** In place of one image `dz`, use the
   slot's own neighbour distance: `min(z − below, above − z)` from
   `slot_bounds_mm`, so a slot never captures a contour that lies closer to
   its neighbour. `Auto` remains ½·min(that, contour plane gap), so an HDSS
   stack denser than the image still shows only its nearest recorded plane.
   `Custom` is unchanged (user-set mm).
3. **SDF resolution hint:** a named accessor,
   `VolumeGeometry::finest_step_mm()`, documented as *a resolution hint, never
   a position*. On a non-uniform axis it returns the smallest slot step, which
   only makes the SDF grid finer (the existing voxel-budget fallbacks handle
   the cost) and the plane-grouping tolerance smaller. Smaller is the safe
   direction, because the tolerance must never merge two recorded planes
   (plan-48 XOR). On a uniform axis it equals `dz`, so the output is
   bit-identical.

   This is the one deliberate exception to "no `dz()`", so keep it narrow.
   Positioning code must not call it. Review rule: every call site is a grid
   resolution or tolerance, never `× slot index`.

**Header spacing.** `SamplingGeometry.slice_spacing` has two sources with
different authority:

- `ReferencedImage` (`rtstruct_worker.rs:741`): copied from the referenced
  image's header, the value §3.2 distrusts. `contour_plane_gap` prefers it over
  the measured contour gaps. For referenced data, take the plane gap from the
  measured contour offsets (or the image slot positions) and stop reading this
  field. Otherwise a wrong image header resurfaces through the contour path.
- `SourcePixelPlanes`: the ROI's own declaration, the definition of the HDSS
  grid. Keep using it. Optionally, as a verification finding in the same
  spirit as §3.4, report contours whose plane offset does not land on
  `IPP + k · SpacingBetweenSlices` of their declared source pixel planes.

**Step 1 interaction.** On a non-uniform *image* series, step 1 disables
reformats. That also hides the HDSS coronal/sagittal ribs, which don't depend
on the image axis. This isn't a regression, because such series are wrongly
reconstructed today. It's lifted when reformats are migrated (§4 step 3.4).
Uniform image series, which is every HDSS case that works today, are
unaffected by step 1.

## 4. Steps

Each step builds and passes `cargo clippy --workspace --all-targets` and
`cargo test --workspace`.

1. **Detect and stop misleading.** Extend `slice_lattice` with the
   non-uniform result. In `ImageVolume::build`, store slot positions (initially
   as an extra field). Native-plane positioning and raw contour capture use
   them. For a non-uniform volume, coronal, sagittal, 3D, DVH, BEV and
   registration fusion are disabled with a visible reason. Header/position
   mismatch warning (§3.2.5). Measured step for complete uniform stacks
   (changes `complete_stack_keeps_its_metadata_spacing`).
2. **Introduce `VolumeGeometry`.** Add `geometry: VolumeGeometry` beside
   `spacing`. Mark `spacing` `#[deprecated(note = "use geometry; the slice axis
   may be non-uniform")]`. The deprecation warnings are the worklist. Expect
   clippy warnings on this branch until step 4. Do not merge to `main`
   partway unless that is accepted.
3. **Migrate, subsystem by subsystem**, one commit each, turning disabled
   features back on as they're done:
   1. coordinate helpers (`geometry.rs`, `bev.rs`, `slice_extraction/*`);
   2. viewport render + input (cursor, crosshair, scrolling);
   3. overlays (`dose_layer.rs`, `structure_cache/*`, markers);
   4. reformat display bands (§3.3);
   5. DVH, conformity, ROI table;
   6. meshing / 3D / isodose;
   7. SEG, defacing, MLC pane;
   8. dose loader (non-uniform `GridFrameOffsetVector`).

   Also change everything that stores or passes a copy of the tuple: the
   compiler cannot follow an `f32` that was copied out.
   `TaskResult::SeriesViewerSpacing { spacing_mm: (f32, f32, f32) }`,
   `viewer.pending.spacing_mm`, helpers taking `(dz, dy, dx)` (e.g.
   `fallback_intersect_segments`, `voxel_to_patient`), and cached spacings
   (structure mask grid, `mlc_pane` `mask_spacing`). These take
   `&VolumeGeometry` / `&ImageVolume` instead.
4. **Delete `spacing`.** Any remaining or future use is a compile error.
5. **BRTO reference check** (§3.4). Independent of 2–4 apart from needing the
   slot positions from step 1. Can be done right after step 1. Referenced
   contours only; HDSS and unreferenced contours keep slab capture (§3.6).

Then update CLAUDE.md: the invariant "a volume's Z index is not a frame index"
gains "and Z positions come from `VolumeGeometry`, never `z · dz`".

## 5. Tests

- `slice_lattice`: mixed 3/5 mm stack → non-uniform result with the exact
  offsets; jittered uniform stack still uniform; uniform stack with gaps
  unchanged.
- `ImageVolume::build`: non-uniform stack keeps one slot per frame, positions
  equal the IPP projections, no interpolated values anywhere.
- `VolumeGeometry`: `slot_to_mm`/`mm_to_slot` round-trip; `nearest_slot`;
  `slot_bounds_mm` at both ends and at a 3→5 mm transition; uniform and
  `Positions` agree on a uniform input.
- `voxel_to_patient` / `patient_to_voxel` round-trip on both axis kinds.
- Header mismatch: complete stack with wrong `SpacingBetweenSlices` uses the
  measured step and warns.
- BRTO check: contour on its referenced image → shown on that slot, no flag;
  contour 1 mm off its referenced image → flagged; reference to a missing
  instance → flagged.
- HDSS regression guard: the existing `SourcePixelPlanes` tests in
  `structure_cache/raw_contour.rs` (capture tolerance) and
  `structure_mesh/mod.rs` (tilted / dense stacks, SDF) pass **unchanged**. On a
  uniform image axis, the mesh and the capture tolerance are bit-identical to
  before.
- HDSS on a non-uniform image axis: an HDSS ROI with no references is never
  flagged and never snapped to a slot; the slab around a 3 mm slot next to a
  5 mm slot captures only contours within its own half-gaps; a dense HDSS
  stack still shows one recorded plane per slot (`Auto`).
- Referenced data with a wrong image header: `contour_plane_gap` uses measured
  gaps, not `SamplingGeometry.slice_spacing` from the image header.
- Fixture: the phantom (plan-58) gains a *variable spacing* export option
  (e.g. 5 / 3 / 5 mm zones) so the series path is tested end to end without
  clinical data. Its RTSTRUCT export references images per contour, giving a
  BRTO fixture as well.

Manual GUI checklist (user): the mixed-spacing head-and-neck series. Axial
slices at true positions; raw contours on their referenced images with
interpolation off; reformats show 3/5 mm bands; status line and header
warning; disabled features say why (step 1).

## 6. Open points

1. **Reformat display on a non-uniform axis. Decided: fine raster** (first
   option below; §3.3 updated accordingly). Today a coronal/sagittal image
   is one texture with one row per Z slot, drawn into a rectangle `nz · dz`
   high (`plane_phys_size`, `slice_extraction/mod.rs:84`), so every row gets
   the same height. The *Image interpolation* setting is the texture filter
   (`TextureOptions::NEAREST` / `LINEAR`, `mpr_viewer/mod.rs:601`). With
   3 mm and 5 mm slots the rows need different heights. Two ways to draw that:
   - **Fine raster.** Build the reformat image with rows at a small fixed
     step (e.g. 0.5 mm) along the normal. Each row takes the pixels of the
     slot covering it (nearest: rows are repeated, values never mixed) or, with
     interpolation on, a blend of the two slots around it weighted by true mm
     distance. Rows are uniform again, so the existing texture and overlay
     code stay as they are. Costs: more rows (344 mm / 0.5 mm ≈ 690 instead of
     87; ~1.4 MB for 512 columns); band edges rounded to the raster step
     (≤ ¼ mm at 0.5 mm). The texture filter stays the user setting: NEAREST
     keeps bands sharp, and LINEAR over an already-linear ramp changes
     nothing visible.
   - **Per-slot quads.** Keep the one-row-per-slot texture and draw it as `nz`
     strips, each strip as tall as its slot (`slot_bounds_mm`). Band edges are
     exact and memory doesn't grow. But it needs custom mesh drawing in place of
     the single image rectangle. With interpolation on, the GPU filter blends
     by texture coordinate, not by mm, which is wrong where thickness changes,
     so the interpolated case needs a separate path anyway.
2. ~~Tolerance for "contour lies on its referenced image"~~ **Decided: 0.01 mm**,
   as specified by IHE-RO BRTO.
3. ~~Flag non-uniform series in the archive tree / series overview~~
   **Decided: no.**
4. Plan-62 (shear): revisit with per-slot origins (§3.1) instead of
   de-shearing by resampling. **Deferred**, not part of this plan.

## 7. Implementation notes

- **Steps 1–4 in one pass.** `ImageVolume::spacing` was removed outright and every
  consumer migrated, so there was no deprecation phase and no feature had to be
  disabled in between (§4 step 1's "refuse" option is unused).
- **What counts as uniform.** A stack is `Uniform` only if every slice lies within
  0.05 mm of the fitted grid (`UNIFORM_RESIDUAL_MM` in `slice_lattice.rs`). IPP
  rounding jitter passes. Alternating 4.8 / 5.2 mm steps don't, so those slices keep
  their measured positions. A lattice with gaps whose slices sit off the grid keeps
  its blank slots *and* its positions (gap slots spread between their neighbours).
  An over-budget gap now gives one slot per image at its position instead of
  consecutive stacking.
- **Axial plane.** Overlays (contours, markers, geometry tools) on the native plane
  now use the *displayed* slot's position, `slot_to_mm(cursor.axial_index())`,
  instead of the fractional `cursor.z · dz`. The dose layer already did this. On a
  uniform axis this changes only a cursor left between slices (after a drag on a
  reformat), where the overlays used to sit off the shown image.
- **Capture slab.** `axial_capture_tolerance_mm` keeps its signature. Its `dz` is
  now `VolumeGeometry::slot_gap_mm(slot)`, the distance to the nearer neighbour,
  which equals `dz` on a uniform axis.
- **RT Dose.** An uneven `GridFrameOffsetVector` is no longer resampled: the frames
  keep their offsets (`Positions`). The dose wash samples it directly (its map is
  affine in mm along the normal). DVH, conformity, isodose and the 3D iso surfaces
  use `ImageVolume::uniform_resampled()`, a derived uniform grid at the finest step,
  linear in mm, instead of per-slot weights.
- **SEG.** The mask grid step is measured from the frame planes; the header hint is
  used only for a single plane. Uneven frame stacks are gridded at a step that
  evenly divides the span and is no coarser than the finest gap. Each frame fills
  the grid planes of its own band, so values are repeated, never interpolated, and
  no zone leaves holes.
- **BRTO check** (`ui/mpr_viewer/reference_check.rs`): computed once per change of
  volume, structures or slot UIDs. Flagged contours get a "!" mark on the axial
  view, and the ROI pane lists them per ROI; clicking one jumps to its slice. The
  pane also has the opt-in "flag contours without an image reference" toggle.
  Contours whose referenced instance is missing keep slab capture, so they stay
  visible.
- **Status line.** There is a "Slices" row in the sidebar summary, and the header /
  non-uniform notice is shown in the viewer's warning banner.
- **Not done:** the phantom *variable spacing* export fixture (§5). The series path
  is covered by synthetic-frame tests in `image_volume.rs` / `slice_lattice.rs`
  instead.
