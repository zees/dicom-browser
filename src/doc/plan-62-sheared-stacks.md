# Plan 62 — Sheared (gantry-tilted) slice stacks in the viewer

Status: **proposal**. Split out of plan-58 §7.4 (risk) / P9 step 9.6, which
found that the series loader does not handle a sheared stack. The phantom
export can now produce one (*Geometry: Sheared (gantry tilt)*), so it serves as
the fixture.

---

## 1. Problem

A CT acquired with a tilted gantry has image planes tilted about L–R (IOP
oblique), but the table moves along S–I. Consecutive slices therefore step
along S–I, not along the plane normal: the stack is **sheared**. Each slice is
offset in-plane from the one below by `feed · sin(tilt)` along the column
direction, while the planes are `feed · cos(tilt)` apart.

`ImageVolume` cannot express this. It holds `origin`, `spacing (dz, dy, dx)`
and `iop`, and every consumer maps voxel `(i, j, k)` to
`origin + i·dx·row + j·dy·col + k·dz·normal`. The MPR build
(`task_handler/mpr.rs`) sorts the frames by `IPP · normal`, takes `origin`
from the first frame and `dz` from `SpacingBetweenSlices` (or
`SliceThickness`), and drops each slice's in-plane offset. As a result:

- the anatomy is sheared in the sagittal and coronal views (a 20° tilt over
  200 mm drifts ~70 mm by the top of the stack);
- structures, dose, registrations and markers, all in patient mm, drift off
  the image with height;
- `slice_lattice` still works, because it measures along the normal.

`model::detect_radial` does not catch it either, and should not: a sheared
stack is a parallel stack.

## 2. Options

**A. De-shear at load (recommended).** When the frames show a shear, shift
each slice `k` in-plane by `−k · shear` (sub-pixel, linear interpolation along
the shift) onto an orthogonal stack. The IOP stays the same, the origin is
slice 0's IPP, `dz` is the plane distance, and the in-plane extent is
optionally widened by the total shift so no pixel is cut. This is the usual
gantry-tilt correction (dcm2niix, 3D Slicer). `ImageVolume` stays
orthogonal, so **no consumer changes**: MPR, masks, 3D, DVH, registration and
overlays work unchanged.

**B. Carry the shear in `ImageVolume`.** Add a shear term and teach every
`voxel_to_patient` user, slice extraction, mask resampling, meshing and the
3-D view to honour it. That touches dozens of call sites for an uncommon
acquisition, and every new consumer would have to remember it. Rejected.

## 3. Design (option A)

- **Detection** (`model::slice_lattice` or a new `model::shear`): from the
  sorted frames' IPPs and the series IOP. With step `s = IPP[k+1] − IPP[k]`,
  the in-plane part `s − (s·n) n` is the shear per slice. It is a shear when
  that part is consistent over the stack (tolerance as in `slice_lattice`) and
  larger than ~0.01 × pixel spacing. Irregular in-plane offsets (two
  acquisitions sharing a series) are left alone, as now.
- **Correction** in `ImageVolume::build` (it already re-lays frames for
  missing slices). A per-slice in-plane translation is a separable 2-D
  resample; for the common case of a shear along the column axis it is a
  1-D shift per row.
- **`GantryDetectorTilt`** is not used. The standard says it is "not intended
  for mathematical computations", and the IPPs are authoritative. It may be
  logged as a cross-check.
- **Instance-bound features.** `slice_source` still maps Z → instance (a
  shifted slice is still `Instance(k)`), but pixel coordinates in a shifted
  slice no longer equal the instance's own pixel coordinates. Anything that
  maps volume pixels to instance pixels (KOS/PR markers, the attribute
  editor's pixel picks, the defacing write-back of plan-57) must apply the
  shift or be disabled on corrected volumes. Inventory these first.
- **UI.** A note in the viewer ("gantry tilt corrected: 20°") and a
  `warn!` with the measured shear.

## 4. Tests

- The plan-58 phantom: export *Sheared* 20° on a 4 mm grid, load through the
  `FilesystemBackend` series path, and compare the `ImageVolume` with a render
  of the same anatomy on the corresponding orthogonal grid (HU within the
  interpolation error at the head's edges; geometry exact).
- Missing slice in a sheared stack: lattice and shear together.
- Not sheared: an ordinary oblique stack (plan-58
  `an_oblique_series_keeps_its_geometry`) is untouched.
- Irregular in-plane offsets: no correction.

## 5. Open points

1. Widen the in-plane extent by the total shift, or keep the matrix and crop?
   Widening keeps every acquired pixel but changes the volume's in-plane size.
2. Whether the corrected volume should be flagged (e.g. in `ImageVolume`),
   so the instance-bound features can refuse instead of silently mis-mapping.
