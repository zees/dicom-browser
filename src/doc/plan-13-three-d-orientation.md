# Plan 13 — Correct 3D-view placement of CT surfaces vs structures for non-HFS orientations

Status: **implemented** (✅, 2026-07-15; awaiting manual GUI verification).
Follow-up to `plan-12-contour-seg-orientation.md`, which
fixed the 2D MPR overlays. The 3D pane has the same identity-IOP assumption, but on
the **opposite side**: there it is the CT skin/bone surface (and the camera target)
that is misplaced, while the structure meshes are already correct.

## Context

After plan 12, contours/SEG render correctly in the three 2D viewports for FFS. In the
**3D view**, however, the structure meshes are still displaced relative to the skin /
bone surface for non-HFS orientations. The user perceives "the 3D contours are
displaced" — but the analysis shows the structures are the *correctly* placed objects;
it is the CT iso-surface that sits in a mirrored frame.

## Root cause

The 3D scene's nominal world frame is **absolute patient LPS mm** (the shader
transforms `world = vertex` directly, [three_d.rs:1371-1378](../ui/mpr_viewer/three_d.rs#L1371-L1378)).
The scene has five inputs, and they disagree about that frame:

| Scene input | How it's placed | Frame | FFS |
|---|---|---|---|
| Structure meshes | patient-local + `vol.origin` (`structure_to_surface_with_offset`, [three_d.rs:1512-1547](../ui/mpr_viewer/three_d.rs#L1512-L1547), call site [three_d_pane.rs:827-856](../ui/mpr_viewer/info_pane/three_d_pane.rs#L827-L856)) | **true patient LPS** | ✓ correct |
| Beam overlays | RT Plan isocenter (raw DICOM) ([three_d_pane.rs:629-698](../ui/mpr_viewer/info_pane/three_d_pane.rs#L629-L698)) | true patient LPS | ✓ correct |
| Orientation labels + axis lines | pure LPS axes ([three_d_pane.rs:297-338](../ui/mpr_viewer/info_pane/three_d_pane.rs#L297-L338)) | true patient LPS | ✓ correct |
| **Skin/bone iso-surface** | `corner_pos = origin + index·spacing` on **+patient axes** ([three_d.rs:455-459](../ui/mpr_viewer/three_d.rs#L455-L459)) | voxel-grid mm rebased at origin (**pseudo-patient**) | ✗ mirrored |
| **Camera target ↔ 2D cursor sync** | `target = origin + cursor·spacing` on +patient axes ([three_d_pane.rs:165-174](../ui/mpr_viewer/info_pane/three_d_pane.rs#L165-L174)) | pseudo-patient | ✗ wrong point |

`extract_iso_mesh` places voxel `(i,j,k)` at `origin + (i·dx, j·dy, k·dz)` — the
identity-IOP special case again. For FFS (`col_dir = −x`, `normal = −z`, origin at the
max-x / max-z corner of the anatomy) the true CT anatomy occupies
`[origin − N·spacing, origin]` in x and z, but the mesh is built into
`[origin, origin + N·spacing]` — the skin/bone surface is **reflected through the
origin planes** (equivalently: rotated 180° about the y axis through `origin`, so also
anatomically mirrored — patient left renders on the labelled-R side). The structure
meshes sit at their true patient coordinates, so the two are displaced by up to twice
the volume extent — exactly the reported symptom. `IsoBuildResult.center_mm` (the
initial camera target/radius, [three_d.rs:254-282](../ui/mpr_viewer/three_d.rs#L254-L282))
is derived from the misplaced skin/bone AABB, so the camera frames the wrong region
too and the correctly-placed structures can end up entirely off-camera.

The per-frame camera-target sync ([three_d_pane.rs:165-174](../ui/mpr_viewer/info_pane/three_d_pane.rs#L165-L174))
then overwrites the target every frame with the same identity-axes arithmetic, keeping
the orbit centred on the mirrored anatomy.

Everything else is already orientation-correct: the camera up-vector `[0,0,1]`
([three_d.rs:1447](../ui/mpr_viewer/three_d.rs#L1447)) means patient-superior, which is
frame-correct once the scene is true LPS (LPS axes are anatomy-defined, independent of
how the patient lay in the scanner); L/R/A/P/S/I labels, beams, and structures need no
change.

## Design decision — fix the CT surface into true patient LPS, not the structures

Two options:

1. **Move the structures into the skin/bone pseudo-patient frame** (project through the
   IOP like the 2D fix did). Rejected: beams, orientation labels, and axis lines are
   all true-LPS — they'd all need the inverse warp, and the anatomy would still render
   mirrored against the L/R labels (a clinically dangerous lie for FFS data).
2. **Build the skin/bone mesh in true patient LPS** by mapping voxel indices through
   the IOP basis — the same `voxel_to_patient` math the slice extraction and the 2D
   fix already use. One site to fix (plus the camera-target sync), and every scene
   input then shares one frame; the anatomy also becomes anatomically correct
   (patient left on the labelled-L side) for all orientations, including HFP/decubitus.

Option 2 is the fix. For identity IOP it reproduces today's output exactly.

## Changes

### 1. Iso-surface extraction — map voxel indices through the IOP ([three_d.rs](../ui/mpr_viewer/three_d.rs))

- `spawn_iso_build` / `build_iso_surfaces` already receive the `Arc<ImageVolume>`;
  read `volume.iop` there (field at [image_volume.rs:23](../model/image_volume.rs#L23)),
  defaulting to identity `[1,0,0, 0,1,0]` when absent (preserves current behaviour).
- Thread the basis into `extract_iso_mesh` and replace the corner-position arithmetic
  ([three_d.rs:455-459](../ui/mpr_viewer/three_d.rs#L455-L459)):

  ```rust
  // col_dir = iop[0..3], row_dir = iop[3..6], normal = cross(col_dir, row_dir)
  corner_pos[c] = [
      origin[0] + ii*sp_x*col_dir[0] + jj*sp_y*row_dir[0] + kk*sp_z*normal[0],
      origin[1] + ii*sp_x*col_dir[1] + jj*sp_y*row_dir[1] + kk*sp_z*normal[1],
      origin[2] + ii*sp_x*col_dir[2] + jj*sp_y*row_dir[2] + kk*sp_z*normal[2],
  ];
  ```

  Same semantics as `geometry::voxel_to_patient`
  ([geometry.rs:49-66](../ui/mpr_viewer/geometry.rs#L49-L66)); note the downsampled
  `spacing`/`dims` already include the `step` factor, so the formula applies unchanged.
  Perf: a handful of extra multiply-adds per corner in an already-parallel build —
  negligible; optionally hoist `index·spacing·axis` per loop level if profiling says
  otherwise.
- **Winding / normals are safe:** `(col_dir, row_dir, normal)` is right-handed by
  construction (`normal = col × row`, det = +1), so the index→patient map is a proper
  rotation + translation. `emit_tet_triangles` orients each triangle geometrically
  against the inside corner, and vertex normals are recomputed from the transformed
  triangles — no sign fix-ups needed.
- `IsoBuildResult.center_mm` / `radius_mm` are computed from the (now correct)
  vertices — the initial camera framing fixes itself.
- Update the stale comment at [three_d.rs:1447](../ui/mpr_viewer/three_d.rs#L1447)
  (`up = [0,0,1]`): it is patient-superior in **patient LPS**, not "voxel space".

### 2. Camera-target ↔ cursor sync — same projection ([three_d_pane.rs](../ui/mpr_viewer/info_pane/three_d_pane.rs))

Replace the identity-axes arithmetic at
[three_d_pane.rs:165-174](../ui/mpr_viewer/info_pane/three_d_pane.rs#L165-L174) with
`geometry::voxel_to_patient(iop, volume.origin, volume.spacing, cursor.x, cursor.y,
cursor.z)` (identity IOP fallback). The module already imports from
`super::super::geometry`. Without this, the orbit centre would still track the
mirrored point even after §1 — the anatomy would be correct but the camera would look
at empty space when following the 2D cursor.

### 3. Doc-comment cleanup (drive-by, no behaviour change)

`ImageVolume::iop`'s doc ([image_volume.rs:20-23](../model/image_volume.rs#L20-L23))
labels the six cosines `[row_x.., col_x..]` while `geometry.rs` (and DICOM PS3.3
C.7.6.2.1.1) treat `iop[0..3]` as the direction of increasing **column index** (the
"first row" direction cosines). Same vector, misleading name — reword the doc to match
the `geometry.rs` convention referenced by both the 2D fix and this plan, so the next
orientation bug doesn't start here.

## What is intentionally *not* touched

- Structure upload path (`collect_structure_uploads`,
  `structure_to_surface_with_offset`) — already true patient LPS.
- Beam overlays, orientation labels/axis lines, `world_to_screen` — already true LPS.
- BEV, DVH, 2D overlay paths — patient-space consumers, unaffected by frame of the
  3D CT surface.
- Oblique (tilted-gantry) volumes: §1 handles them *better* than before (the surface
  lands at true patient coordinates), with the usual caveat that the voxel grid itself
  is the source approximation. No extra work needed here.

## Files touched
- [src/ui/mpr_viewer/three_d.rs](../ui/mpr_viewer/three_d.rs) — IOP-basis corner
  positions in `extract_iso_mesh`; plumb `volume.iop` through `build_iso_surfaces`;
  comment fix at the camera up-vector.
- [src/ui/mpr_viewer/info_pane/three_d_pane.rs](../ui/mpr_viewer/info_pane/three_d_pane.rs)
  — camera-target sync via `voxel_to_patient`.
- [src/model/image_volume.rs](../model/image_volume.rs) — `iop` doc-comment reword.

## Verification
- `cargo build` and `cargo clippy` clean.
- `cargo test` — the two Windows filesystem tests fail pre-existing (standing memory
  `windows-test-failures`); not a regression.
- **New unit test** (in `three_d.rs`, mirroring the existing mesh tests in
  `structure_mesh.rs`): synthetic volume with a high-HU sphere at a known voxel-index
  centre, built once with identity IOP and once with FFS IOP `[-1,0,0, 0,1,0]`;
  assert the extracted mesh's AABB centre lands at `voxel_to_patient(centre_index)`
  in both cases (FFS centre ≠ identity centre — that's the point), and that the
  identity result matches the pre-change placement (HFS regression pin).
- **Manual** (use the `run` / `verify` skill; `find-test-data` to locate an FFS
  dataset with RTSTRUCT/SEG):
  1. FFS CT + RTSTRUCT → open the 3D pane: contours sit *inside* the skin surface at
     the anatomically correct location; patient left is on the **L**-labelled side.
  2. Scroll the 2D cursor → the 3D orbit centre follows the same anatomy.
  3. RT Plan beams (if available on an FFS plan) → beam lines meet the isocenter
     inside the correct anatomy.
  4. HFS dataset → 3D view pixel-identical to before (no regression).

## Open questions / decisions
1. None blocking. If profiling shows the per-corner multiply-adds matter on very large
   volumes, hoist the per-axis increment vectors out of the inner loops (pure
   refactor, same output).
