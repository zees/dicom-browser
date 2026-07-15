# Plan 12 — Correct contour / SEG overlay rendering for non-HFS orientations

Status: **implemented** (✅, 2026-07-14; §2 optional fast-path not added — the oblique
slicer's BVH straddle cull covers it). UI-render + SEG-materialize change. No public API break;
no change to how contours/meshes are stored (they stay in patient-local mm), only to
how the overlay is *sliced and projected to screen*, plus how a SEG mask is *placed*.

## Context

When RT Structure Set contours or DICOM Segmentation (SEG) masks are overlaid on an
image volume whose **Patient Position is not HFS** (Head First Supine) — most commonly
**FFS** (Feet First Supine) — the overlay is either **absent** or **mis-placed**
(mirrored / rotated / offset). The base image itself is correct; only the structure
overlay is wrong. Reported specifically for FFS.

Nothing in the codebase reads Patient Position `(0018,5100)` or the `HFS`/`FFS`
strings — orientation is (correctly) inferred everywhere from
`ImageOrientationPatient` (IOP) direction cosines. The bug is that the **structure
overlay path drops the IOP** and assumes the voxel grid is axis-identical to the
patient LPS axes, which is true only for HFS.

## Root cause

Three coordinate systems are in play:

| Space | Definition | Used by |
|---|---|---|
| **Patient LPS mm** (RCS) | raw DICOM coordinates | `ContourData`, SEG `ImagePositionPatient` |
| **Patient-local mm** | `patient − origin_mm`, still on **patient axes** | how contours/meshes are stored |
| **Voxel-grid mm** | `voxel_index · spacing`, on the **IOP axes** | base image texture, cursor, screen mapping |

The base image is drawn in **voxel-grid mm**: screen-u = `vx·dx`, screen-v = `vy·dy`
([slice_extraction.rs:669-673, 697-701](../ui/mpr_viewer/slice_extraction.rs#L669-L701)),
with the volume sorted so voxel-z advances along `IPP·normal` and the origin at the
min-projection corner ([task_handler.rs:728-771](../app/task_handler.rs#L728-L771)).

The overlay, however, maps **patient-local mm straight to screen** with an identity
assumption, in [structure_cache.rs:76-83](../ui/mpr_viewer/structure_cache.rs#L76-L83):

```rust
let plane_mm = match plane {
    Plane::Axial => cursor.z * dz,   // voxel-grid coordinate, always ≥ 0
    Plane::Coronal => cursor.y * dy,
    Plane::Sagittal => cursor.x * dx,
};
let to_screen = |a| map_plane_mm_to_screen(a[0], a[1], ...);  // patient x,y → screen u,v
```

`plane_mm` (voxel-grid) is then compared against the contour's **patient-z**
(`contour_mean_z`, [structure_cache.rs:591-609](../ui/mpr_viewer/structure_cache.rs#L591-L609))
and sliced along **patient axes** (`intersect_axial/coronal/sagittal`,
[structures.rs:68-86](../model/structures.rs#L68-L86); the mesh path
`intersect_mesh_with_axis_plane`,
[structure_mesh.rs:887](../ui/mpr_viewer/structure_mesh.rs#L887)); and `to_screen`
maps patient x/y straight to screen without ever projecting onto `col_dir`/`row_dir`.

The function even **receives** the orientation and ignores it: `_target_iop` at
[structure_cache.rs:61](../ui/mpr_viewer/structure_cache.rs#L61) is unused. The current
code is exactly the `IOP = identity` special case of the correct projection. The
**markers** path two blocks down already does it right — it projects the patient offset
through `col_dir`/`row_dir`/`normal`
([viewport_render.rs:371-397](../ui/mpr_viewer/viewport_render.rs#L371-L397)) — which is
why markers land correctly on FFS but contours don't.

### Correct transform

Patient-local point `p` → voxel-grid mm is a projection onto the IOP basis
(`col_dir = iop[0..3]`, `row_dir = iop[3..6]`, `normal = col × row`):

```
u = dot(p, col_dir)     [= vx·dx]
v = dot(p, row_dir)     [= vy·dy]
w = dot(p, normal)      [= vz·dz]
```

For HFS this is the identity (`u=x, v=y, w=z`), reproducing today's output exactly. The
per-viewport slicing basis is a selection of these three axes:

| Viewport | slice plane fixed axis | screen-u axis | screen-v axis | plane offset |
|---|---|---|---|---|
| Axial | `normal` | `col_dir` | `row_dir` | `cursor.z · dz` |
| Coronal | `row_dir` | `col_dir` | `normal` | `cursor.y · dy` |
| Sagittal | `col_dir` | `row_dir` | `normal` | `cursor.x · dx` |

(Matches `in_plane_cursor_mm` / `plane_phys_size`, and the `v_flip` applied to the
coronal/sagittal v axis is unchanged.)

### Per-orientation behaviour (why "absent" vs "mis-placed")

FFS ⇒ IOP `[-1,0,0, 0,1,0]` ⇒ `col_dir = −x`, `normal = −z`:

| Orientation | normal | Axial viewport | Coronal / Sagittal |
|---|---|---|---|
| **HFS** | +z | ✓ correct | ✓ correct |
| **FFS** | −z | **absent** — `plane_mm ≥ 0` can't match `contour_z ≤ 0` (origin at max-z); even if matched, X mirrored | drawn but mirrored in X **and** Z |
| **FFP** | −z | **absent** (same z sign flip) + row mirrored | mirrored |
| **HFP** | +z | z matches → **appears but rotated 180°** in-plane | mirrored |
| **Decubitus L/R** | ±z | in-plane axes swapped → **rotated 90°** | wrong |
| **Oblique** (tilted gantry) | arbitrary | axis-aligned slicing can't represent the plane | wrong |

The **"no object at all"** symptom is precisely FFS/FFP in the **axial** viewport:
`origin_z = max patient-z`, so every `contour_local_z ≤ 0` while
`plane_mm = cursor.z·dz ≥ 0`; the ½-slice tolerance match
([structure_cache.rs:596-609](../ui/mpr_viewer/structure_cache.rs#L596-L609)) never
fires. Everything else is the **"not correct"** symptom.

## Design decision — fix at the render boundary, not at the source

The tempting fix is to rotate contour points into voxel-grid mm once at
materialization so the whole downstream pipeline "just works". **Rejected**, because
the reconstructed mesh is patient-space geometry consumed by more than the MPR overlay:

- **Beam's-eye-view** slices the mesh with an oblique plane built from patient-space
  isocenter/right/up vectors (`beam_plane_boundary_segments` →
  `intersect_mesh_with_oblique_plane`, [structure_cache.rs:922](../ui/mpr_viewer/structure_cache.rs#L922)).
- The **3D pane** and **DVH** consume the same patient-space mesh.

Rotating at the source would silently break those. So contours and meshes **stay in
patient-local mm** and we fix only the MPR overlay projection, using the IOP the
function already receives. Conveniently, an oblique-plane mesh slicer that returns
`(u, v)` projected onto a supplied basis **already exists** and is exactly what we need:
`intersect_mesh_with_oblique_plane(mesh, iso, right, up)`
([structure_mesh.rs:936](../ui/mpr_viewer/structure_mesh.rs#L936)).

## Changes

### 1. Render mapping — project the overlay through the IOP ([structure_cache.rs](../ui/mpr_viewer/structure_cache.rs))

`draw_structure_overlays` currently takes `_target_iop: Option<[f32; 6]>` and ignores
it. Use it. Derive the per-viewport basis `(fixed_axis, u_axis, v_axis)` from the table
above (fall back to identity when IOP is absent, preserving current behaviour).

- **Slice offset:** keep `plane_mm = cursor.{z,y,x} · d{z,y,x}` — it is already the
  correct voxel-grid offset along the fixed axis.
- **Mesh path (also the SEG path):** replace
  `intersect_mesh_with_axis_plane(mesh, plane, plane_mm)`
  ([structure_cache.rs:110](../ui/mpr_viewer/structure_cache.rs#L110)) with
  `intersect_mesh_with_oblique_plane(mesh, iso, u_axis, v_axis)` where
  `iso = scale3(fixed_axis, plane_mm)`. Its returned `(u, v)` are already in the
  correct screen-mm space, so they feed `map_plane_mm_to_screen` directly (drop the
  identity `to_screen(a[0], a[1])` for this path). For identity IOP this is
  bit-for-bit equivalent to the axis-plane slice.
- **Raw contour path** (`raw_contour_segments` / `raw_axial_segments` /
  `raw_perpendicular_segments`, [structure_cache.rs:575-707](../ui/mpr_viewer/structure_cache.rs#L575-L707))
  and the **geometric fallback** (`fallback_intersect_segments` →
  `intersect_axial/coronal/sagittal`): generalize the fixed-axis-index comparison
  (`contour[i][axis]` vs `plane_mm`) and the in-plane projection (`[a[u], a[v]]`) to
  dot products against `fixed_axis` / `u_axis` / `v_axis`. `contour_mean_z` becomes
  "mean projection on the fixed axis". Add a small `project_point(p, axis) = dot3(p,
  axis)` helper and thread the basis through these functions. Identity IOP reproduces
  the current index-based behaviour.
- **Raw vertex dots + tooltip** (`draw_raw_vertex_dots_and_tooltip`,
  `project_3d_to_view_plane`, [structure_cache.rs:336-515](../ui/mpr_viewer/structure_cache.rs#L336-L515)):
  project vertices with the same basis for placement. The tooltip's *absolute patient
  mm* line stays correct as-is — it adds `ct_origin` back to the patient-local point
  ([structure_cache.rs:398-402](../ui/mpr_viewer/structure_cache.rs#L398-L402)), which
  is unaffected because the stored coordinates remain patient-local.

The call site already passes `viewer.iop()`
([viewport_render.rs:232](../ui/mpr_viewer/viewport_render.rs#L232)) — no signature
change at the boundary; just rename `_target_iop` → `target_iop` and use it.

### 2. Reuse / confirm the oblique mesh slicer ([structure_mesh.rs](../ui/mpr_viewer/structure_mesh.rs))

`intersect_mesh_with_oblique_plane` ([structure_mesh.rs:936](../ui/mpr_viewer/structure_mesh.rs#L936))
is reused verbatim. Confirm the `iso`/`right`/`up` convention matches §1 (plane through
`iso` with normal `right × up`; outputs `dot(p−iso, right)`, `dot(p−iso, up)`). If a
per-frame perf regression shows up (it slices all triangles rather than using the AABB
fast-path in the axis version), add an oblique AABB reject or an axis-aligned fast path
when `u_axis`/`v_axis` are canonical — optional, measure first.

### 3. SEG mask placement — honour the IOP ([seg_worker.rs](../app/seg_worker.rs))

The SEG reconstruction hardcodes `col → +x`, `row → +y`, `z → +z` when computing the
voxel-(0,0,0) patient position
([seg_worker.rs:388-393](../app/seg_worker.rs#L388-L393)) and buckets frames by
`(z − z0)/dz` with `z0 = min patient-z`
([seg_worker.rs:305-319](../app/seg_worker.rs#L305-L319)). For FFS (`col_dir = −x`) the
mask is mirrored in-plane and its z-origin sits at the wrong corner relative to the
volume. Because `SegMask` is an **axis-aligned grid on patient axes**
([structures.rs:102-122](../model/structures.rs#L102-L122)) and
`build_sdf_from_mask` places it at `origin_mm + index·spacing` on +patient axes
([structure_mesh.rs:392-431](../ui/mpr_viewer/structure_mesh.rs#L392-L431)), the mask
must be **resampled onto a patient-axis-aligned grid** so that increasing index =
increasing patient coordinate:

- Compute each occupied voxel's **true patient position** using the frame IOP:
  `patient = ipp + c·col_sp·col_dir + r·row_sp·row_dir` (z from the frame's IPP).
- Choose `origin_patient_mm` as the **min patient corner** across occupied voxels
  (per axis), and integer-index each voxel by
  `round((patient − origin)/spacing)`. Sign flips (e.g. `col_dir = −x`) then simply
  reverse the index order — the grid stays axis-aligned on patient axes, and
  `materialize_segments` subtracting the volume origin lines it up with the volume.

This handles all **axis-aligned** orientations (HFS/FFS/HFP/FFP/decubitus), which is
what the existing `is_axial` guard ([seg_worker.rs:288](../app/seg_worker.rs#L288))
already assumes. True oblique SEG remains approximate (documented, guarded) — a fully
general fix would give `SegMask` its own IOP and orient the SDF→mesh step, deferred as
out of scope for the FFS report.

Update the `SegMask` doc comment ([structures.rs:104-122](../model/structures.rs#L104-L122))
to state the grid is patient-axis-aligned *by construction/resampling*, and that the
in-plane axes are derived from the frame IOP.

## Files touched
- [src/ui/mpr_viewer/structure_cache.rs](../ui/mpr_viewer/structure_cache.rs) — use
  `target_iop`; oblique slice for mesh/SEG; IOP-basis projection for raw + fallback +
  vertex paths.
- [src/ui/mpr_viewer/structure_mesh.rs](../ui/mpr_viewer/structure_mesh.rs) — reuse
  `intersect_mesh_with_oblique_plane` (no change unless the optional fast-path is added).
- [src/app/seg_worker.rs](../app/seg_worker.rs) — IOP-aware voxel placement + origin.
- [src/model/structures.rs](../model/structures.rs) — doc-comment update on `SegMask`
  (no field change in the axis-aligned approach).

No change to `rtstruct_worker.rs` storage, `ImageVolume`, the mesh build pipeline, BEV,
the 3D pane, or DVH — geometry stays patient-local mm.

## Verification
- `cargo build` and `cargo clippy` clean.
- `cargo test` — the two Windows filesystem tests fail pre-existing (standing memory
  `windows-test-failures`); not a regression.
- **New unit tests:**
  - Overlay projection: a known contour + a synthetic FFS IOP `[-1,0,0, 0,1,0]` →
    assert the axial slice at the contour's plane returns non-empty segments at the
    mirrored-correct screen coordinates; assert identity IOP output is unchanged
    (regression pin for HFS).
  - Extend the existing SEG-mask mesh tests
    ([structure_mesh.rs:1444-1480](../ui/mpr_viewer/structure_mesh.rs#L1444-L1480)) with
    a non-identity IOP sphere: assert the reconstructed mesh centre lands at the true
    patient centre (not the mirrored one).
- **Manual** (use the `run` / `verify` skill):
  1. Load a CT with **FFS** Patient Position plus an RTSTRUCT referencing it → contours
     appear on the correct slices, aligned to anatomy, in all three viewports.
  2. Same with a **SEG** series → mask overlay aligned, not mirrored.
  3. Re-check an **HFS** dataset → pixel-identical to before (no regression).
  4. If available, spot-check **HFP** / a decubitus dataset.

## Open questions / decisions
1. **Oblique SEG** — axis-aligned resample now (covers the report), or generalize
   `SegMask` with its own IOP for true obliques? Plan defaults to the former; note the
   latter as a follow-up.
2. **Oblique mesh-slice perf** — is the AABB fast-path loss measurable at interactive
   frame rates for large structures? Measure before adding the optional canonical
   fast path in §2.
3. **True-oblique image volumes** (tilted-gantry CT, non-axis-aligned IOP): the
   render-boundary fix handles the contour/mesh path correctly (oblique slice), but the
   axis-aligned SEG resample degrades. Confirm this is acceptable scope for now.
