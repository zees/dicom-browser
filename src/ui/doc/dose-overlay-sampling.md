# Dose Overlay Sampling Strategy

## Problem

The dose wash overlay samples the dose grid for every CT pixel on every render frame using full trilinear interpolation (8 array lookups + 7 interpolations per pixel). This made panning and scrolling noticeably slower once a dose overlay was loaded.

## Solution

Two sampling modes are now supported via `DoseSamplingMode` in `slice_extraction.rs`:

| Mode | Cost per pixel | When used |
|---|---|---|
| `NearestNeighbor` | 1 array lookup | Display at zoom ≤ 1× |
| `Trilinear` | 8 lookups + 7 lerps | Display at zoom > 1×; always for point measurements |

`extract_slice_image` receives the current zoom factor and selects the mode automatically. At normal and zoomed-out scales the dose grid is coarser than the CT pixel grid, so nearest-neighbor is visually indistinguishable from trilinear for the wash display.

## Measurement accuracy

Point dose measurements (double-click marker → `PointMarker.dose_gy`) call `dose_sample_trilinear` directly in `mod.rs` and are not affected by the display sampling mode. Measured Gy values remain precise regardless of zoom level.

## Key functions

- `dose_sample_nearest` — single-voxel lookup with bounds check (`slice_extraction.rs`)
- `dose_sample_trilinear` — 8-tap trilinear interpolation (`slice_extraction.rs`)
- `composite_dose_overlay` — per-pixel parallel compositing loop, accepts `DoseSamplingMode` (`slice_extraction.rs`)
- `extract_slice_image` — top-level slice extraction, selects mode from zoom (`slice_extraction.rs`)
