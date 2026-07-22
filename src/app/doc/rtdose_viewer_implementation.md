# RT Dose Viewer — Implementation Notes

## Overview

`TreeAction::ViewRtDose` is now implemented.  It opens an MPR viewer for an RT
Dose instance.  Two display modes exist depending on whether a linked RT
Structure Set is present in the same RT Bundle:

| Bundle contents | Mode |
|---|---|
| RT Dose + RT Structure Set | Dose-wash overlay on the CT referenced by the RTSTRUCT |
| RT Dose only (orphan bundle) | Dose grid as the primary MPR volume |

---

## Data flow

### Mode 1 — RTSTRUCT + dose (typical clinical bundle)

```
ViewRtDose handler (tree_actions.rs)
  ├─ Thread A  open_rtstruct_viewer()  →  load_rtstruct_into_mpr()
  │             loads RTSTRUCT + referenced CT frames
  │             sends: SeriesViewerFrame*, MprVolumeReady, RtStructContoursReady
  │
  └─ Thread B  load_dose_selection()   (dose_worker.rs)
                loads the initial dose set (single dose, or an auto-summable
                set of disjoint PLAN tiles — see plan-14) and combines it
                sends: DoseSelectionReady { tab_idx, overlay, decoded, … }
```

Both threads are spawned simultaneously from the handler, so CT image
retrieval and dose decoding proceed **in parallel**. When the bundle's PLAN
doses overlap spatially (ambiguous — alternative calculations), **no dose
thread is spawned**; the dose selection dialog opens instead and the user's
Apply triggers `TabAction::ApplyRtDoseSelection` → `load_dose_selection`.
Re-selection reuses grids from the viewer's `dose_grid_cache`.

`load_dose_overlay` (used by the KOS composite path) still delivers a single
dose as `DoseOverlayReady`.

### Mode 2 — Dose-only (orphan bundle)

```
ViewRtDose handler
  └─ open_dose_viewer()  +  load_dose_selection(as_primary = true)
                             sends: SeriesViewerSpacing, SeriesViewerIop,
                                    SeriesViewerWl, MprVolumeReady,
                                    DoseSelectionReady { overlay: None, … }
```

The (combined) dose grid is treated as the primary volume.  Window/level is
initialised to `[0, max_dose]`.  No overlay is added in this mode — the dose
is shown as a greyscale MPR, suitable for spatial review without a CT
background.  (`load_dose_as_primary` remains for the KOS path.)

---

## RT Dose decoding (`dose_worker.rs :: decode_dose`)

RT Dose DICOM objects carry their pixel data as multi-frame integer arrays
with a linear scaling factor.

| DICOM Tag | Name | Use |
|---|---|---|
| (0028,0010) | Rows | Grid height |
| (0028,0011) | Columns | Grid width |
| (0028,0008) | NumberOfFrames | Grid depth |
| (0028,0100) | BitsAllocated | 32 (typical) or 16 |
| (0028,0030) | PixelSpacing | In-plane spacing (mm) |
| (0020,0032) | ImagePositionPatient | Origin of first frame (mm) |
| (0020,0037) | ImageOrientationPatient | Row + column cosines |
| (3004,000C) | GridFrameOffsetVector | Per-frame offsets from origin along normal (mm) |
| (3004,000E) | DoseGridScaling | Stored integer → Gray conversion factor |
| (7FE0,0010) | PixelData | Multi-frame raw bytes |

**Decoding steps:**

1. Read `GridFrameOffsetVector` to determine slice spacing
   (`offsets[1] - offsets[0]`; uniform grid assumed).
2. Read raw pixel bytes; interpret as little-endian `u32` (or `u16`)
   for each voxel.
3. Multiply each stored integer by `DoseGridScaling` → voxel value in Gy.
4. Store as `Array3<f32>` (layout `[z, row, col]`) inside an `ImageVolume`.
5. Track `max_dose` across all voxels for `display_range`.

The resulting `ImageVolume` carries `(slice_sp, row_sp, col_sp)` as spacing
and `ImagePositionPatient` of the first frame as origin — exactly the same
geometry contract as CT volumes, so the same patient-space math applies.

---

## Overlay model (`model/overlay.rs`)

```rust
pub struct OverlayLayer {
    pub label:         String,
    pub volume:        Arc<ImageVolume>,   // Arc: cheap per-frame snapshot
    pub iop:           [f32; 6],           // dose grid orientation
    pub colormap:      Colormap,           // Wash (default), Hot, Jet
    pub alpha:         f32,                // opacity [0, 1]
    pub display_range: (f32, f32),         // (0 Gy, max_dose Gy)
    pub visible:       bool,
}
```

`volume` is wrapped in `Arc` so the per-frame render snapshot (`DoseOverlayParams`)
is a pointer copy, not a full voxel-array clone.

---

## Dose-wash compositing (`slice_extraction.rs`)

The dose wash is composited **inside the existing `rayon::spawn`** that
generates MPR textures.  The structure SDF cache is built in a separate
background thread.  These two workloads therefore run **in parallel**.

### `composite_dose_overlay`

Called from `extract_slice_image` after the base slice (greyscale or reg
overlay) has been rendered.  Uses `par_iter_mut` over the pixel buffer.

**Per-pixel algorithm:**

```
screen pixel (sr, sc)
  → primary voxel (xv, yv, zv)          [from plane + cursor]
  → patient mm (px, py, pz)             [origin + IOP + spacing]
  → dose offset (dx, dy, dz)            [patient_pt − dose_origin]
  → dose voxel (dc, dr, dz_f)          [project onto dose IOP axes / spacing]
  → trilinear sample → dose_value (Gy)
  → t = (dose_value − d_min) / d_range
  → colour = colormap.map(t, alpha)
  → alpha-blend over primary pixel
```

The key difference from the registration overlay is that **no registration
matrix is needed**: the dose grid is defined in the same patient coordinate
system as the CT.  Patient coords are projected directly onto the dose grid
axes using dot products.

### Trilinear interpolation (`dose_sample_trilinear`)

Samples the dose `Array3` at continuous voxel position `(z, row, col)`.
Out-of-bounds voxels return 0.0 (transparent boundary).

### Alpha blending (`blend_dose_pixel`)

```
out_r = primary_r × (1 − α) + dose_r × α
```

Applied only when `colormap.map(t, alpha).a() > 0`, i.e. only for non-zero
dose regions.

---

## Viewer wiring (`mpr_viewer/mod.rs`)

Per render frame:

1. Find the first `visible` overlay in `viewer.overlays`.
2. Build a `DoseOverlayParams` — cheap because `volume` is `Arc`.
3. Wrap in `Arc<Option<DoseOverlayParams>>` (same pattern as `RegOverlayParams`).
4. Pass to `rayon::spawn` → `extract_slice_image(…, dose_overlay)`.

The structure overlay (`draw_structure_overlays`) runs **after** the texture
is painted on screen, in the UI thread.  The dose texture compositing runs
**before** that, in the rayon worker.  Both can proceed in parallel with the
structure SDF cache building happening in yet another background thread.

---

## Parallelism summary

| Work | Thread |
|---|---|
| RTSTRUCT + CT loading | `std::thread::spawn` A |
| RT Dose decoding | `std::thread::spawn` B (started at same time as A) |
| Per-viewport texture + dose-wash compositing | `rayon::spawn` |
| Structure SDF cache building | dedicated background thread |

Threads A and B are independent (different DICOM objects, different `TaskResult`
variants) so they race to completion with no synchronisation overhead.

---

## Reusability for `ViewRtPlan`

`ViewRtPlan` follows the same pattern:

```
tab_idx = open_rtstruct_viewer(…, ss_uids, false)
std::thread::spawn(|| load_plan_specific_data(…, tab_idx, tx, ctx))
```

`open_rtstruct_viewer` now returns `usize` (the tab index) precisely so
callers like `ViewRtPlan` can attach additional overlay workers without any
further refactoring.
