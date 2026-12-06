# Plan 82 — Stack grid viewer (lightbox mode of the series tab)

Status: **implemented (v1)**; departures from the original plan are marked *As built*.

## Goal

Next to the MPR layout, the series tab gets a classic **grid ("lightbox") view**:
the acquired images of the series side by side in a 3×3 or 4×3 grid, read left
to right, top to bottom. Every cell is labelled with its slice coordinate
(`z = −87.5 mm` for a transversal series). The mouse wheel scrolls through the
stack until the last image sits in the lower-right cell. While scrolling, a
stack indicator shows where in the series the visible images are.

### Decided up front

| Question | Decision |
|---|---|
| Home | A **mode of the existing series tab** (`TabContent::Mpr`), toggled `MPR \| Grid`. Not a new tab variant. |
| Layout in Grid mode | Covers the **whole tab**: the 2×2 quadrants *and* the right sidebar are hidden. A one-line header carries patient, series and the grid controls. Switching back restores the MPR layout exactly as it was. |
| Grid sizes | **3×3** and **4 columns × 3 rows**. |
| Order | By slice position, **superior / anterior / right first** (transversal / coronal / sagittal), with a reverse toggle. Not InstanceNumber. |
| Wheel step | **Configurable in Settings**: one row per notch (default) or one image per notch. |

### Why a mode and not a tab

`ImageVolume.data[z]` *is* the acquired image (the volume keeps the acquisition
grid; reformats are derived), so every grid cell is just one Z slot of the
volume the tab already has. A mode needs no second load path, no second copy of
the frames (`prepare_for_build` drains them into the volume), no new dedup or
workspace recipe, and it shares W/L and patient info with the MPR. A separate
tab would duplicate all of that for no gain.

### Out of scope (v1)

- **Series that are not one stack.** A 3-plane localizer is split by
  `series_stacks`, so the grid shows the same stack the MPR shows. Radial
  series keep their own viewer. The cell source is an abstraction (§3) so a
  raw-frame source can be added later without touching the grid UI.
- **Grid before the volume is built.** The toggle is disabled until
  `MprVolumeReady`; the existing building placeholder shows meanwhile.
- **Overlays on cells** (markers) and reference lines on a localizer. These
  are follow-ups (§9). (Zoom/pan, contours and dose were added after v1: §9
  items 2 and 4.)

---

## 1. Which images are cells

A cell is one **acquired instance**: a Z slot whose `SliceOrigin` is
`Instance(_)`, or every slot when `slice_source` is `None` (complete stack).

- `Blank` slots (gaps) are **skipped**. The grid shows the images that exist;
  the gap is visible in the stack indicator (§5) and in the coordinate jump
  between neighbouring cells.
- `Copied` slots (single-gap fill, *Image → Missing slices*) are **skipped as
  well**: they are not instances, and the invariant forbids presenting a copied
  slice as the instance it was copied from.

The grid is offered only for a volume built from an image series. A volume
synthesized for a dose-only, SEG-only or KOS tab without an image series has no
acquired instances to show. The toggle is hidden there; the test is "the volume
came through `ImageVolume::build` from frames" (non-empty `slice_sop_uids`).

## 2. Order

1. Work out the plane from the volume IOP with the existing
   `labels::classify_plane` (nearest cardinal plane + tilt).
2. The "first" patient direction, in LPS:
   transversal → superior `(0, 0, +1)`, coronal → anterior `(0, −1, 0)`,
   sagittal → right `(−1, 0, 0)`.
3. Let `n` be the volume's slice normal (`row × col` cosines). Slot index
   increases along `n`, so if `n · first > 0` the cells go in **descending**
   slot order, otherwise ascending.
4. The reverse toggle flips that. It is per tab, not a setting.

The result is `ordered_slots: Vec<usize>` (Z slots, already filtered per §1),
recomputed only when the volume changes. Everything below indexes into it.
`ordered_slots[k]` → `z` is the **only** way from a cell to the volume, so the
"Z index is not a frame index" invariant holds by construction.

## 3. The cell list

*As built:* no trait. With a single source, a trait would be indirection with
nothing to choose between. The seam is the plain cell list `GridCells` (slot,
patient position, printed coordinate and gap flag per cell, plus plane name,
edge letters and physical size). Everything downstream addresses cells by
their position in that list. A later frame-based source (mixed-orientation
series, streaming) produces the same list and an image function, and can
become a trait or enum then, when a second implementation exists to shape it.

The cell image uses the **same pixel mapping as the axial viewport** (grayscale W/L,
MONOCHROME1, `volume.color` for RGB volumes), factored into a small
`native_slice_image(vol, z, wc, ww)` in `slice_extraction`, rather than a
second windowing routine. It is in fact `extract_slice_image` on the axial
plane with no overlay and no base swap, so it reads the slot directly with no
resampling: a lightbox shows the acquired pixels. It runs on rayon, one task
per cell in flight.

## 4. Cell label: the coordinate

The coordinate is always in **patient mm** (DICOM LPS), never MPR-local mm. The
grid must not mix up the two frames (see the invariant).

- Position of the slot's image: `p = volume.voxel_to_patient([0, 0, z_acq])`,
  where the slot's acquired offset comes from `slot_ipp_offsets_mm[z]` when
  present (the plane the instance was actually acquired in), else
  `geometry.slot_to_mm(z)`. This is the instance's ImagePositionPatient.
  *Checked:* sheared stacks (plan-62) are still a proposal, and the volume
  drops the per-slice in-plane offset. So `origin + offset · n` is what the
  volume itself places there; when plan-62 lands, this is the line to revisit.
- Label by plane: transversal `z = p.z`, coronal `y = p.y`, sagittal
  `x = p.x`, one decimal, mm. *As built:* this applies up to
  `TILT_OBLIQUE_DEG` (30°), the same threshold at which `plane_title` stops
  naming a single plane, so a gantry-tilted CT still reads by `z`. Beyond
  that, the label is the position along the normal, `d = p · n` (normal
  oriented towards the reading start), and the header carries the plane name
  (`Oblique (Transversal/Coronal, 40°)`).
- Each label is per cell, so a non-uniform slice axis (plan-76) needs no
  special case.
- Cell text: the coordinate bottom-left (prominent), the image's position in the
  stack `37/120` top-left (muted). Small anatomical edge letters on every cell
  (`anatomical_edge_labels(iop)`).
- The orientation figure is **not** drawn per cell (it would be 12×
  clutter); the header names the plane instead.

## 5. Scrolling and the stack indicator

State: `first: usize`, the index into `ordered_slots` of the upper-left cell.
`cells = cols × rows`, `n = len()`.

- **Clamp:** `first ∈ 0 ..= n.saturating_sub(cells)`. With `n` not a multiple
  of `cols`, the last position is not row-aligned. This is intended: it is what
  puts the last image exactly in the lower-right cell. When `n ≤ cells` there
  is no scrolling and the trailing cells are empty.
- **Wheel:** raw `MouseWheel` events, as in the radial viewer (the smoothed
  delta would step several times per notch). One notch = the configured unit:
  `cols` images (row) or 1 image. **Shift+wheel** uses the other unit. Stepping
  back from a non-aligned end position goes to the previous row-aligned
  position, so row mode returns to the aligned rhythm.
- **Keys:** PgUp/PgDn = one page (`cells`), Home/End = first/last position,
  ↑/↓ = one row, ←/→ = one image.
- **Switching 3×3 ↔ 4×3** keeps the image that was upper-left as near to
  upper-left as the clamp allows. The reverse toggle keeps the same *images*
  in view (the window is mirrored).

**Stack indicator**: a slim vertical track along the right edge of the grid
area.
- Track = the whole stack (by index, so every image gets equal height). A band
  marks `[first, first + cells)`. Small ticks mark where gaps (skipped `Blank`/
  `Copied` slots) fall between images.
- A readout next to the band: `Images 37–48 / 120 · z −120.0 … −87.0 mm`.
- **Visibility:** shown while scrolling and for ~1.5 s after the last
  wheel/key step, then fades over ~0.3 s (`request_repaint_after` drives the
  fade; no repaint loop when idle). Always shown while the pointer is over the
  track.
- **Interaction:** dragging the band scrubs; a click on the track pages towards
  the click.

## 6. Other interactions

- **Window/level:** right-drag in any cell, same sensitivity and readout as the
  MPR viewports. `window_center`/`window_width` are the MPR viewer's own fields,
  so the MPR picks up a W/L changed in the grid and vice versa.
- **Double-click a cell:** switch to MPR mode with the cursor on that slot. The
  MPR cursor's in-plane position is kept; only Z changes.
- **Entering Grid mode:** the window opens so that the MPR's current axial slot
  is visible (in the first row where the clamp allows).
- **Hover:** a tooltip on the cell with the SOP Instance UID and the full image
  position. *As built:* no InstanceNumber, because the frame order that holds
  it is drained into the volume build. The `slice_sop_uids` lookup goes through the slot, as
  the invariant requires.

## 7. Where the code goes

| Piece | Location |
|---|---|
| `GridViewState` (mode-local state: `first`, layout, reversed, indicator timer, per-cell textures + pending receivers), order/clamp/step logic, rendering | new `src/ui/mpr_viewer/grid_view.rs` (pure helpers at the top, unit-tested) |
| `native_slice_image` | `src/ui/mpr_viewer/slice_extraction/mod.rs`, shared with the axial path |
| `view_mode: SeriesViewMode { Mpr, Grid }`, `grid: GridViewState` fields; early branch in `MprViewer::show` after the volume check: Grid draws header + grid over the whole `avail` rect and returns | `src/ui/mpr_viewer/mod.rs` |
| `MPR \| Grid` toggle in the MPR layout | next to the full-screen button in the lower-right viewer corner, plus the Grid header's own toggle |
| Setting `grid_wheel_step: GridWheelStep { Row, Image }` (default `Row`) | `src/config/settings.rs`; Settings → **Image** tab; propagated to open viewers through the same `*_changed` path as `image_interpolation` |
| Setting `default_series_view: DefaultSeriesView { Mpr, Grid }` (default `Mpr`): the view a *plain image series* tab opens in (`view_series` → `open_series_mpr(.., start_in_grid)` → `MprViewer::start_in_grid`). RTSTRUCT/SEG/KOS/dose/REG tabs and the deface viewer always open in MPR (the RT tools live in the MPR sidebar; the grid's contour and dose overlays are opt-in, §9 item 2); attaching the deface tool to a tab in the grid switches it to MPR (`show_mpr_layout`). Workspace restore overrides it with the saved `view_mode`. New tabs only. | `src/config/settings.rs`; Settings → **Image** tab; `src/app/tree_actions/{viewer_open,deface_actions}.rs` |
| Workspace: `view_mode`, `grid_layout`, `grid_reversed`, `grid_first_sop_uid` | `MprState` (`src/workspace`), `src/ui/mpr_viewer/workspace_state.rs` |

`maximized_quadrant` is untouched by Grid mode and comes back unchanged.

**Textures:** *as built*, cached **per slot**, not per cell position, so
scrolling a row reuses the images that stay on screen. Each texture is updated
with `set` on a W/L change and evicted when its slot leaves the screen. A
cell never draws another slot's texture, only a stale-W/L one of its own slot,
so an image can never sit under the wrong label. Dirty cells are
extracted on rayon with the viewport poll/schedule pattern (at most one task per
cell in flight, the stale texture stays on screen until the new one lands), so a
W/L drag over 12 cells never blocks the UI thread. Cell image rect = physical
size (`cols·col_mm × rows·row_mm`) fitted into the cell, so non-square pixels
keep their aspect.

**Workspaces store the first visible image by SOP UID**, not by index: an index
is not stable across a reload that gains or loses instances. On restore, a
missing UID falls back to `first = 0`.

## 8. Tests (unit, machine-independent)

- Order: transversal HFS volume (normal +z) → descending; a FFS / reversed-IOP
  volume → ascending; coronal → anterior first; sagittal → right first; the
  reverse toggle flips each.
- Slot filter: `Blank` and `Copied` excluded, `Instance` kept, `None` → all.
- Clamp & stepping: `n < cells`, `n == cells`, `n % cols != 0` end position
  puts the last image lower-right; row-step back from the unaligned end; layout
  switch keeps the upper-left image; mirrored window on reverse.
- Label: cardinal planes print the right axis in patient mm (an `origin_mm`
  shift must not change it); oblique prints along-normal + plane name;
  non-uniform axis labels each slot at its own position.
- Workspace round-trip of the new `MprState` fields, including a stale
  `grid_first_sop_uid`.

## 9. Follow-ups (not v1)

1. `FrameGridSource`: grid for mixed-orientation series (localizers), and as an
   early view while the volume is still building.
2. ~~Contour/SEG outlines on cells.~~ **Done, with dose.** The header gets
   *Contours* and *Dose* toggles to the left of the grid sizes, shown only
   when the tab has structures / a dose overlay; both start off. Contours go
   through the MPR's own `draw_structure_overlays` on the axial plane at the
   cell's slot (raw/smoothed mode, vertex dots, BRTO flags, per-ROI
   visibility all as in the MPR; hovering a contour highlights it in every
   cell and replaces the cell tooltip with the ROI's). The grid calls
   `ensure_structure_masks` itself, so SEG meshes build when a tab opens in
   the grid. The dose wash is `dose_layer::native_dose_layer`: rendered on
   the rayon pool per slot, only over the dose footprint, at the image's
   pixel pitch (so zoom never re-renders it), cached with the slot's image
   texture and keyed by `DoseOverlayParams::signature`. A cell counts as
   ready for the scroll hold only once its wash is in too. The grid shows the
   MPR's visible dose, else the first loaded one (it has no sidebar to switch
   one on). Saved in the workspace as `grid_show_contours` / `grid_show_dose`.
3. Optional scout panel: a reformat with lines at the visible slice positions.
4. ~~Ctrl+wheel zoom shared across all cells.~~ **Done.** Ctrl+wheel zooms
   about the pointer, left-drag pans; one `zoom` (× fit-to-cell, clamped to
   `ui::zoom` bounds) and one `pan_mm` (image-centre offset in image mm, so a
   layout change keeps the view) for every cell, kept while scrolling. The pan
   is clamped to half the image extent so the image never leaves the cell.
   *Fit (NN%)* in the header resets; it shows only when zoomed or panned.
   Saved in the workspace as `grid_zoom` / `grid_pan_mm` (`None` = fit).
   Textures stay native resolution — no re-render on zoom.
5. **Scroll without flicker (done).** Cells render off-thread, so a scrolled-to
   cell had no texture for a few frames and drew black. Now (a) one page
   before and after the window is rendered ahead and kept in the cache (only
   uncached slots — a stale-W/L neighbour refreshes when it scrolls in), and
   (b) while any cell of the scrolled-to window lacks a texture, the last
   *complete* window is drawn instead, images and labels together, for at
   most 250 ms (`window_to_draw`, `HOLD_MAX_S`). Holding whole windows, never
   single cells, keeps the rule that a texture shows only under its own slot's
   label. After a timed-out hold nothing is held until a complete window has
   been drawn, so the grid never flips between old and new.

## 10. Manual test checklist (for the user)

1. Open a transversal CT series → toggle **Grid**: sidebar and quadrants gone,
   header shows patient + series, 3×3 grid, most superior image upper-left,
   `z =` labels decreasing left→right, top→bottom.
2. Wheel down to the end: last image in the lower-right cell; the indicator
   appears while scrolling and fades ~1.5 s later; the readout range matches the
   cell labels.
3. Switch to 4×3: upper-left image stays put. Toggle reverse: same images,
   mirrored order.
4. Settings → Image → wheel step = one image: each notch shifts by one; Shift+
   wheel shifts by a row. Switch back.
5. Right-drag W/L in a cell → back to MPR: same W/L there.
6. Double-click a cell → MPR opens at that slice (check the axial label).
7. A series with a missing instance: the gap is skipped in the grid, ticked on
   the indicator, and no cell shows a copied slice (also with *Missing slices*
   fill on).
8. A coronal and a sagittal MR series: anterior-first / right-first order,
   `y =` / `x =` labels; an oblique MR: along-normal label with the oblique
   plane name.
9. A series with ≤ 9 images: no scrolling, no indicator, trailing cells empty.
10. Save a workspace in Grid mode mid-stack, reload: Grid mode, layout, order
    and first image restored.
11. An RT bundle tab: grid shows the CT; switching back to MPR keeps
    structures, dose and the active info pane.
12. Same tab: *Contours* and *Dose* buttons appear left of 3×3 / 4×3 (a
    plain CT tab shows neither). Turn on *Contours*: outlines match the MPR
    axial view at the same slice, ROIs hidden in the MPR stay hidden, and
    hovering one highlights it in all cells with its name. Turn on *Dose*:
    the wash matches the MPR, sits under the contours, and scrolling doesn't
    flicker it. Zoom / pan keep both aligned with the image.
13. A SEG tab opened straight into the grid (workspace): segment outlines
    appear once the mesh build finishes.
14. Save a workspace with both toggles on, reload: both still on.
