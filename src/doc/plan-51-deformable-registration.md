# Plan 51 — Deformable registration (IHE-RO DRRO)

## Goal

Open a Deformable Spatial Registration (…66.3) like a rigid REG: the
*Registered* image set is the base, the *Source* image set is fused on top,
warped through the deformation vector field (DVF). Later phases warp dose and
contours through the same field and visualise the field itself.

Reference: IHE-RO Technical Framework Supplement *Deformable Registration in
Radiation Oncology (DRRO)*, Rev 1.2 Trial Implementation, 2025-11-26
(<https://www.ihe.net/uploadedFiles/Documents/Radiation_Oncology/IHE_RO_Suppl_DRRO.pdf>).
In DRRO terms this plan implements the **Deformable Displayer** (phase 1–2), the
display half of the **Dose Deformer** (phase 3) and of the **Contour Deformer**
(phase 4). Storing deformed objects is out of scope (see *Later*).

## Status

**Phase 1 implemented** (pending the manual GUI test). Deviations from the
design below:

- The DICOM parser lives in `src/app/deformable_reg.rs`, not `src/model/` —
  `model` has no DICOM dependency and both consumers are in `app`.
  `split_items` (side detection) is shared with the Series Overview scan;
  `parse_deformable` adds the field for the viewer.
- `RegMapping` / `DeformableInfo` live in `model/deformation_field.rs` (the
  MPR viewer does not import `app`).
- `MprViewer` keeps the rigid `reg_matrix_*` fields and gains
  `reg_deformable`; the two are exclusive. `RegParsed` no longer carries a
  matrix (nothing read it before the secondary arrived).
- Test data: `examples/make_drro.rs` exists as planned.

**Phase 2 partly implemented** (pending the manual GUI test):

- Overlay pane "⇄ Undeformed" switch: the Source through `M_post · M_pre`
  alone (`DeformableMapping::undeformed_matrix`).
- Arrows and a deformed grid (`field_layer.rs`) on one screen lattice
  (shared spacing slider and length gain), drawn with the painter. Both show
  Δ as stored: arrow from x to x + Δ(x), grid points moved to x + Δ(x). The
  image content moves the other way (−Δ); kept deliberately.
- A per-pixel direction-colour wash (hue = in-plane direction) was tried and
  removed again: hard to read.
- Still open: the |Δ| wash and the Jacobian map.

## DRRO semantics (the parts that matter for code)

- `DeformableRegistrationSequence` (0064,0002) has **exactly two items**:
  - **Registered** item: no grid, Registration Type Code `125021` (Frame of
    Reference Identity), no pre-deformation matrix. Its Source FoR UID equals the
    REG's own `FrameOfReferenceUID`.
  - **Source** item: carries the `DeformableRegistrationGridSequence` (0064,0005),
    Registration Type Code `125022`/`125024`/`125026`, an optional
    `PreDeformationMatrixRegistrationSequence` (0064,000F, `RIGID`; absent ⇒
    identity) and an optional `PostDeformationMatrixRegistrationSequence`
    (0064,0010) that must be the identity if present.
- **Mapping** (§7.4.1.2), for a point `x` in Registered patient mm:

  ```text
  x_source = M_pre · x + Δ(x)
  ```

  Δ is interpolated **at `x` in Registered space** (the grid lives in the
  Registered RCS), not at `M_pre · x`. This is a *pull-back*: warping an image
  or dose from Source onto Registered needs only forward evaluation, never an
  inverse. The field is not invertible in general.
- ⚠ **Direction of `M_pre`**: it maps *Registered → Source*. That is the
  **opposite** of the rigid REG matrix (which maps item source → registered and
  the rigid viewer inverts it into `reg_matrix_inv`). `M_pre` is used as-is,
  never inverted.
- **Grid geometry**: `ImagePositionPatient` = grid point (0,0,0);
  `ImageOrientationPatient` gives the row (i) and column (j) directions, the
  slice (k) direction is `row × col`; `GridDimensions` (UL ×3) = (nx, ny, nz);
  `GridResolution` (FD ×3) = (rx, ry, rz) mm. The supplement's formula is
  written axis-aligned (`start + i·res`); the code must honour IOP
  (`IPP + i·rx·row + j·ry·col + k·rz·normal`) — real grids may be flipped.
- **`VectorGridData`** (0064,0009, OF): `3·nx·ny·nz` float32, one (Δx, Δy, Δz)
  triplet per point, x fastest, then y, then z. **NaN is allowed** and must be
  handled safely.
- Interpolation and out-of-grid behaviour are explicitly outside DRRO's scope.

## Decisions (proposed — confirm before implementing)

| Question | Proposal |
|---|---|
| Rendering | **Per-pixel mapping in slice extraction**, not a pre-warped volume. The overlay already maps every screen pixel Registered → Source through `matrix_inv`; it becomes a mapping enum. No extra volume in memory, no dependency on the primary volume being loaded first, native resolution in every plane. |
| Which item is which | **Grid presence first** (Source has the grid, Registered has none), FoR UID second. FoR alone fails for single-series DVFs (distortion correction, self-registration), where both items share one FoR. |
| Out-of-grid / NaN | The Source sample is "no data" (secondary contributes nothing), same as sampling outside the Source volume today. No extrapolation, no Δ = 0 fallback. |
| Δ interpolation | Trilinear on the grid. |
| Non-conformant objects | Lenient (repo convention): missing `125021`, empty Content Description, missing codes → `warn!` and a line in the Overlay pane's conformance list. Hard errors only where display is impossible (below). |
| Non-identity post-matrix | Apply as `x_source = M_post · (M_pre · x + Δ(x))` and warn — DRRO says it must be identity, so this path is for non-conformant data only. |
| Rigid edit mode | Disabled for deformable registrations in v1 (the Overlay pane hides the edit controls). |
| Base swap / KOS placement | Unchanged: rigid only. `kos_worker` keeps skipping …66.3. |

Hard errors (shown in the tab like other REG viewer errors):
no item with a grid; more than one Source item; `VectorGridData` length ≠
`3·nx·ny·nz` (this also catches encrypted or placeholder data); singular or
non-`RIGID` pre-matrix; a Source side with no loadable images (frame-only
Source, e.g. an atlas).

## Design

### Model — `src/model/deformation_field.rs` (new)

- `DeformationGrid { origin: [f32;3], row: [f32;3], col: [f32;3], normal: [f32;3], dims: [usize;3], res: [f32;3] }`
  with `point(i,j,k)` and `to_index(p) -> [f32;3]` (fractional grid index for a
  patient-mm point).
- `DeformationField { grid, vectors: Vec<[f32;3]> }` with
  `displacement(p) -> Option<[f32;3]>`: trilinear, `None` outside the grid or
  when any contributing corner is NaN.
- `DeformableMapping { pre: [[f32;4];4], post: Option<[[f32;4];4]>, field: Arc<DeformationField> }`
  with `map(p_registered) -> Option<[f32;3]>`, implementing the formula above.
- Pure and UI-independent; all unit tests live here.
- Memory: vendors often export the DVF at image resolution (≈ 512·512·150·12 B
  ≈ 470 MB). Decode the OF bytes straight into the `Vec<[f32;3]>` (one copy, no
  `f64` intermediates) and drop the DICOM object right after.

### Shared parsing — `src/model/deformable_registration.rs` (new)

One parser for both consumers, so they don't drift:

- `parse_deformable(obj) -> Result<ParsedDeformable, String>` returning the
  Registered and Source sides (FoR UID, referenced SOP UIDs), the mapping, the
  label/description/codes, and a `Vec<String>` of conformance warnings.
- Image → series resolution stays in `reg_worker::build_reference_maps` (the
  REG's Common Instance Reference). When an item's `ReferencedImageSequence` is
  absent (DRRO allows that), fall back as `deformable_sides` already does:
  referenced series outside the other side's set.
- `series_overview/registrations.rs::deformable_sides` switches to this parser
  (and so to grid-presence side detection); its tests move or are extended.

### Worker — `src/app/reg_worker.rs`

- `do_load` dispatches on SOP class: `…66.1` → today's path unchanged;
  `…66.3` → `do_load_deformable`.
- `do_load_deformable`: fetch REG → `parse_deformable` → send `RegParsed` for
  the **Registered** series (the existing primary pipeline loads it) → decode
  the **Source** series with the existing `decode_reg_series` /
  `build_reg_volume_spatial` → send the secondary volume with the mapping.
- `TaskResult` changes (`src/app/types.rs`): `RegParsed` and
  `RegSecondaryVolumeReady` carry a `RegMapping` instead of the bare matrix pair:

  ```rust
  pub enum RegMapping {
      Rigid { fwd: [[f32; 4]; 4], inv: [[f32; 4]; 4] },
      Deformable(Arc<DeformableMapping>, DeformableInfo /* label, codes, warnings, DVF stats */),
  }
  ```

  The field is parsed once in the worker; the `Arc` is shared with the UI.

### Viewer — `src/ui/mpr_viewer/`

- `MprViewer` state: replace `reg_matrix_fwd`/`reg_matrix_inv`/`reg_matrix_loaded`
  with a `reg_mapping: Option<RegMapping>` (rigid adjustment applied to the
  `Rigid` arm only). Consumers to update: `mod.rs` (overlay snapshot),
  `viewer_volume.rs` (`apply_reg_overlay`, `refresh_reg_matrices`,
  `reg_edit_active` → false for deformable), `task_handler/rt.rs`,
  `info_pane/registration.rs`, `workspace_state.rs`.
- `slice_extraction/params.rs`: `RegOverlayParams.matrix_inv` →
  `mapping: RegMappingParams` (`Rigid([[f32;4];4])` | `Deformable(Arc<DeformableMapping>)`).
- `slice_extraction/registration.rs`: the "apply M_inv" step becomes
  `match mapping { Rigid(m) => Some(m·p), Deformable(d) => d.map(p) }`;
  `None` → `s_norm = 0`. Coordinates there are already **patient mm**
  (`vol.origin` + voxel offsets) — the DVF is in patient mm too, so no
  MPR-local shift is involved. Per-pixel cost goes up by one trilinear lookup of
  three components; acceptable next to the bilinear sample already done.
- Overlay pane (`info_pane/registration.rs`): for deformable show the content
  label/description, registration type, pre-matrix (instead of the rigid
  matrix), grid dims/resolution/extent, DVF statistics (max and mean |Δ|, NaN
  count) and the conformance warnings. Edit controls hidden.

### Entry points

- `ui/tree_view.rs:1017`: show "View Registration" for …66.3 as well.
- `app/types.rs` `SpecializedViewAction::for_instance` and
  `app/instance_title.rs` already treat modality REG / list …66.1 — add …66.3
  where the SOP class is matched explicitly.
- Series Overview registration graph "Open …" (plan 44) already opens REG
  viewers by UID; nothing to change once `load_registration` dispatches.
- Workspaces: the recipe stores `reg_sop_uid`; restore calls
  `load_registration`, so deformable REGs restore without schema changes. The
  rigid `reg_adjustment` is ignored for them.

## Phases

1. **Deformable Displayer** — model + shared parser + worker dispatch + per-pixel
   mapping + Overlay-pane info. This is the deliverable that makes a DRRO object
   viewable.
2. **Field visualisation** (Overlay pane toggles, drawn in the viewports):
   |Δ| colour wash (reuse the dose-wash colormap machinery), a deformed grid
   overlay (iso-lines of the mapped grid in the current plane), and a Jacobian
   determinant map with folding (det ≤ 0) highlighted. Also useful when the
   Source has no images.
3. **Dose deformation (display)** — a Source-side RT Dose shown on the
   Registered base: the dose overlay's per-pixel lookup goes through the same
   `RegMappingParams`. Requires loading a dose into a REG tab (new tree/overlay
   action), so it is its own phase.
4. **Contour deformation (display)** — RTSTRUCT on Registered → Source maps
   points directly (`d.map`); RTSTRUCT on Source → Registered needs the inverse,
   done via masks: rasterise on the Source grid, pull the mask back like an
   image onto the Registered grid, produce a `Structure3D` with `VoxelMask`
   geometry. Structure-index identity invariant applies to the result.
5. **Recognise deformed objects** — images with derivation code `125027` and a
   `SourceInstanceSequence` to a …66.3 REG (purpose `125028`), and RT Dose with
   `SpatialTransformOfDose = NON_RIGID` + `ReferencedSpatialRegistrationSequence`:
   show the link in the tree/reference views and the registration graph.

**Later (not planned in detail):** Image/Dose/Contour Deformer *storage*
(writing DERIVED\SECONDARY images, NON_RIGID doses and deformed RTSTRUCTs with
the DRRO-required references).

## Tests (automated, machine-independent)

In `model/deformation_field.rs` and `model/deformable_registration.rs`:

- identity field (Δ = 0, `M_pre` = I) → `map(p) == p` across the grid;
- constant Δ = (10, 0, 0) → shift by 10 mm;
- pre-matrix only (translation + rotation) → `map = M_pre · p`, **not** its
  inverse (pins the direction);
- grid with IOP `-1\0\0\0\-1\0` → displacement looked up at the correct
  physical point (pins IOP handling);
- trilinear midpoint between two different vectors;
- NaN corner → `None`; point outside grid → `None`;
- parser: sides by grid presence when both items share one FoR; two Source items
  → error; vector length mismatch → error; non-identity post-matrix → applied +
  warning; missing `125021` → warning only;
- opt-in `DRRO_TEST_FILE` test: parse a real file, assert no error and finite
  statistics; no-op when unset.

## Test data for the manual GUI test

No conformant DRRO object is available locally (the Brainlab REG on the
gateway is an encrypted atlas registration and is out of scope). Two sources:

- **Synthetic** — an `examples/make_drro.rs` (dev tool, not shipped): takes a
  CT/MR series directory and writes a DRRO REG registering the series to
  itself with a known field (constant shift, or a smooth sinusoidal warp). Both
  sides share one FoR, so it also exercises grid-presence side detection. The
  expected display is known exactly.
- **Vendor export** — a DRRO REG plus both image sets from MIM, Velocity,
  RayStation or similar, supplied by the user. Needed to confirm the `M_pre`
  direction against a real producer.

Manual checklist (phase 1), per the `verify` skill:

1. Synthetic constant shift: open the REG → amber Source image is offset by
   exactly the shift in all three planes; the Overlay pane shows the grid
   geometry, |Δ| statistics and no warnings.
2. Synthetic sinusoidal warp: edges bend smoothly, no seams at grid cell borders.
3. Scroll to the grid's edge → the Source fades out beyond the grid, without
   smearing.
4. Vendor export: anatomy of Source and Registered line up in the fusion; the
   blend slider and secondary windowing work as for rigid REGs.
5. Rigid REG regression: an existing …66.1 REG opens and displays as before,
   edit mode still works.
6. Save a workspace with a deformable REG tab, restore it → same fusion.

## Risks

- **`M_pre` direction / vendor variation.** DRRO is explicit (Registered →
  Source), but producers predating the profile may differ. The unit test pins
  our interpretation; the vendor export confirms it. If a producer turns out to
  be inverted, add a per-producer quirk rather than changing the default.
- **Memory** for image-resolution DVFs (hundreds of MB). If this becomes a
  problem, store vectors as `f16` or downsample the field.
- **Render cost** of per-pixel DVF lookups on large viewports. Fallback: cache
  the mapped Source coordinates per (plane, slice) and invalidate on slice change.
