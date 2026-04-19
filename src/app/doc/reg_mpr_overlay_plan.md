# Plan: Registration Overlay in MPR Viewer

## Terminology (MMRO-III)

The IHE-RO MMRO-III profile uses **"primary"** and **"secondary"** — not "fixed" and "moving":
- **Primary**: shares the Frame of Reference with the Spatial Registration object; identified by the identity transformation matrix. (Currently called "fixed" in the code.)
- **Secondary**: the other image set with the non-identity matrix. (Currently called "moving".)

All code, variables, and UI labels must be renamed to use primary/secondary.

## Context

The dedicated REG viewer renders only the axial plane of the primary volume and attempts to resample the secondary volume into it. This breaks when the two series have different orientations (e.g., primary = axial IOP [1,0,0,0,1,0], secondary = sagittal IOP [0,1,0,0,0,-1]). The root cause: `z_m_float` is computed relative to the IPP of the first slice after sorting by instance number — which is not guaranteed to be the spatially-first slice. For a sagittal secondary series, this mismatch maps every primary pixel outside the secondary volume → black.

The MPR viewer already handles arbitrary volume orientations correctly and renders all three planes. Integrating the registration overlay there gives us the correct geometry for free.

## What Changes

### 1. Reuse existing series loading pipeline — drop custom volume building

`reg_worker.rs` currently does its own parallel series decode and volume building (`decode_reg_series`, `build_reg_volume`). This is redundant: the existing MPR series loader already handles spatial sorting, rescale, windowing, and `ImageVolume` construction correctly.

Instead, `reg_worker.rs` only needs to:
- Parse the REG DICOM to extract the two series UIDs and the 4×4 registration matrix.
- Return those UIDs and the matrix. The actual series loading for both primary and secondary volumes is then delegated to the existing series loading path (same as opening any MPR series).

This means the spatial sorting fix comes for free — no changes needed to `reg_worker.rs` volume building because we're not doing any.

### 2. Add registration state to `MprViewer`

Add optional fields to `MprViewer`:
- `reg_secondary: Option<ImageVolume>` — the secondary series volume (loaded via existing pipeline)
- `reg_secondary_iop: [f32; 6]` — secondary series Image Orientation Patient
- `reg_matrix_inv: Option<[[f32;4];4]>` — primary→secondary transform (inverse of the REG matrix)
- `reg_secondary_wc/ww: f64` — secondary series window/level
- `reg_blend: f32` — blend slider (0 = primary only, 1 = secondary only)
- `reg_show_primary: bool`, `reg_show_secondary: bool`

**File:** `src/ui/mpr_viewer.rs`

### 3. Implement per-pixel compositing in the texture build path

The MPR viewer builds textures via `extract_slice_image()` → `hu_slice_to_color_image()` in `src/ui/windowing.rs`. The current output is a grayscale `ColorImage`.

Extend `extract_slice_image()` to accept the optional registration overlay. For each plane, this function already knows:
- The slice index and plane type
- The volume origin, spacing, and IOP (standard axial for the ImageVolume)

For each output pixel, compute patient coordinates, apply M_inv, look up the secondary voxel, and composite blue/amber — identical math to the current REG viewer but now running correctly for all three planes and with the slice-ordering fix in place.

**File:** `src/ui/mpr_viewer.rs` and `src/ui/windowing.rs`

### 4. Wire up loading

When a REG instance is opened, instead of spawning a `TabContent::Registration` tab, load the primary series into a normal MPR tab and attach the secondary series + matrix as the registration overlay.

Alternatively (lower disruption): keep the REG tab type but replace the `RegistrationViewer` widget with the `MprViewer` configured with the overlay.

**Files:** `src/app/mod.rs`, `src/app/task_handler.rs`

### 5. UI controls

When `reg_secondary` is set, the MPR viewer shows an extra control row:
- Blue/amber blend slider
- Show primary / show secondary checkboxes
- Separate WC/WW drag values for each series
- Diagnostic: matrix direction toggle (keep from current REG viewer)

## What the User Experience Looks Like

- REG instance opens an MPR tab (axial/coronal/sagittal views).
- Primary series renders normally in all three planes (blue tint when blended).
- Secondary series overlays in amber, correctly resampled into each plane via the registration matrix.
- The orientation mismatch (axial primary + sagittal secondary) is handled transparently because the patient-coordinate math works in 3D regardless of each volume's native plane.

## Critical Files

| File | Change |
|---|---|
| `src/app/reg_worker.rs` | Strip down to REG DICOM parsing only (series UIDs + matrix); remove volume building |
| `src/ui/mpr_viewer.rs` | Add secondary overlay fields; extend texture build; add blend UI |
| `src/ui/windowing.rs` | Extend `hu_slice_to_color_image` / `extract_slice_image` for overlay compositing |
| `src/app/mod.rs` | Route REG load to MPR tab instead of REG tab |
| `src/app/task_handler.rs` | Handle REG parsed result → load both series via MPR pipeline; populate overlay fields |

## Verification

1. Load a REG with axial primary + sagittal secondary — amber should appear correctly overlaid in all three MPR planes.
2. Blend slider at 0 → only blue (primary grayscale in blue tint). At 1 → only amber (secondary series).
3. Scroll through all three planes — overlay follows anatomy correctly.
4. Uncheck primary → only secondary visible at full intensity. Uncheck secondary → only primary.
