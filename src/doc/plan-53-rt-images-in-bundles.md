# Plan 53 — RT Images in RT Bundles, shown in the MLC pane's ROI mode

> **Revised by plan-57 §7.** The sweep still lists the RT Images of the scope,
> but no longer reads the plan's references to them: the plan → image
> references are resolved **when the bundle is viewed**, from the full plan
> the viewer loads anyway (`rtplan_worker::plan_image_refs`, resolved in
> `on_rt_plan_ready`). The overview's "n RT images" line is gone, and
> `RtBundle::rt_images` with it. The MLC pane gets the same list, only once
> the plan has loaded.

## Goal

RT Bundles keep being built from RTPLAN, RTSTRUCT and RTDOSE, exactly as now.
After those, the sweep takes in the **RT Images that the bundle's plan
references** and attaches them to that bundle. When the bundle is opened, the
MPR viewer's **MLC pane in "ROIs" mode** draws the active beam's RT Image
behind the ROI shadows, at the control point whose gantry angle matches the
image.

The only link used is **plan → image**: a beam of the plan lists the image in
its Referenced Reference Image Sequence (300C,0042), inside Beam Sequence
(300A,00B0) or Ion Beam Sequence (300A,03A2). The beam is the item that holds
the reference. In practice these are DRRs.

RT Images that only reference the plan from their own side (Referenced RT Plan
Sequence / Referenced Beam Number, typically portal/EPID images) are **dropped
entirely**. They are not queried for, retrieved, counted or shown.

## What must not change

RTPLAN/RTSTRUCT/RTDOSE stay the primary parameters. RT Images are taken in
**last** and only attach to bundles that already exist:

- Bundle grouping, order, label (`compute_label`), the "✓ complete" state
  (`is_complete`), the date (`sort_key`), the card preview and its anchor, the
  text filter (`matches_filter`), and the View action's choice of
  dose/plan/structure set stay as they are.
- An RT Image never opens a bundle of its own.
- Taking in RT Images never blocks the bundle's **View** button
  (`Pending::any`).
- The only visible change in the overview is one extra line, `4 RT images`,
  in the list row of a bundle whose plan references images that the archive
  has.

## Current state (relevant code)

- `model/rt_bundle.rs` — `RtPlanInfo`/`RtStructInfo`/`RtDoseInfo`, `RtBundle`,
  pure `assemble_bundles` (plans → standalone structure sets → doses).
- `app/rt_bundle_worker/` — Phase 0 (cache paint), Phase A (live series and
  instance query, `canonical_rt_modality`, `diff_scope`), Phase 1/2
  (`fetch_stage` for plans, structure sets, doses), Phase 3 (preview pass).
  `extract.rs` builds the infos from a partial read.
  `TAG_STOP_RTPLAN = (300C,0061)` already reads the whole Beam Sequence, so the
  references are already on hand. They are just not read yet.
- `rt_bundle_cache/` — `rt_plan` table, `ADDED_COLUMNS` for schema growth,
  `RT_SCAN_GEN = 3`.
- `ui/rt_bundle_viewer.rs` — `show_bundle_row` (Plan / Struct / Dose lines),
  `view_action` → `TreeAction::ViewRtDose` / `ViewRtPlan`.
- `ui/mpr_viewer/info_pane/mlc_pane.rs` — `render_mlc_view`. In
  `MlcBackground::RoiProjection` it fills the rect dark, skips the beam-plane
  texture, and draws the ROI shadows. These are projected with the beam's SAD
  onto the isocenter plane, in the pre-collimation beam frame
  (`right_beam`/`up_beam`). The aperture is drawn rotated by the collimator
  angle on top of that.
- `backend/filesystem/parser/refs.rs::extract_rtplan_image_refs` walks the same
  references for the filesystem index. That helper is backend-specific, so the
  bundle worker gets its own reader in `extract.rs` (same pattern).

## Design

### 1. Model (`model/rt_bundle.rs`)

```rust
/// A plan's beam names this image in Referenced Reference Image Sequence.
pub struct RtPlanImageRef { pub beam_number: i32, pub sop_uid: String, pub sop_class_uid: String }

// RtPlanInfo gains:
pub referenced_images: Arc<[RtPlanImageRef]>,   // plan order, deduplicated by SOP UID

/// A plan-referenced RT Image that the archive actually has.
pub struct BundleRtImage {
    pub beam_number: i32,
    pub study_uid: String, pub series_uid: String,
    pub sop_uid: String, pub sop_class_uid: String,
}

// RtBundle gains (and nothing else changes):
pub rt_images: Vec<BundleRtImage>,
```

`assemble_bundles` gets an extra argument,
`image_locations: &HashMap<String, (study, series, sop_class)>`, and a fourth,
final step. For every plan bundle, each `referenced_images` entry whose SOP UID
is in `image_locations` becomes a `BundleRtImage`, in plan order. References
the archive doesn't have are left out. This step changes nothing else in the
bundle.

Unit tests check that bundles assembled with and without images are identical
except for `rt_images`, that unlocated references are skipped, and that
duplicates are removed.

### 2. Discovery (`app/rt_bundle_worker/`)

- `extract.rs::plan_info` reads the per-beam `ReferencedReferenceImageSequence`
  (photon and ion beam sequences). The stop tag is unchanged.
- Phase A also queries the instances of every `RTIMAGE` series. They go into a
  **separate** `image_locations` map, **not** into `live`. Otherwise
  `diff_scope` would schedule them for retrieval and `mark_seen` would track
  them. **No RT Image is ever retrieved during discovery.** This is a C-FIND
  only, which costs little even for a series with many portal images.
- A failed RTIMAGE instance query only logs a `warn!`. The bundles simply have
  no images from that series.
- No new fetch stage and no new progress label.
- `WorkingSet` holds `image_locations` and passes it to `assemble_bundles`.
  Phase 0 (cache-only paint) has no locations yet, so it shows no image line.
  The line appears with the first update after Phase A, which is the first
  progress update, or the Phase 2 update when nothing needs retrieving.
  Image locations are not cached: the instance query that confirms them runs
  on every open anyway.
- Preview pass: unchanged.

### 3. Cache (`rt_bundle_cache/`)

- `rt_plan` gains `ref_images TEXT` through `ADDED_COLUMNS`. It is encoded like
  `rt_struct.ref_images`, with the beam number added.
- **Bump `RT_SCAN_GEN` to 4.** Cached plans were scanned without their
  references, so every plan is read again once on the next open. Plans are
  small.
- No new table and no new `RtKind`.

### 4. Bundle overview (`ui/rt_bundle_viewer.rs`)

`show_bundle_row` gets one line after the doses, shown only when
`!bundle.rt_images.is_empty()`. It is styled like the other lines and reads
just `4 RT images`, with no kind breakdown, since these are DRRs. It has no
Open button. The card view is unchanged.

### 5. Carrying the images into the viewer

`TreeAction::ViewRtDose` and `ViewRtPlan` gain
`rt_images: Vec<BundleRtImage>`. `view_action` copies `bundle.rt_images`, and
`tree_actions` passes it on to the new MPR tab (`MprViewer.rt_image_refs`).

Every other way in (tree context menu "View RT Plan", workspace restore) passes
an empty list. Those entry points are out of scope.

### 6. Loading the pixels (`app/rtimage_worker.rs`, new)

The pixels load lazily, the first time the MLC pane is in ROI mode on a beam
that has referenced images. The viewer then requests **all of that beam's**
images that are not loaded or loading. That is usually one DRR, a few for an
arc with DRRs at several angles. The worker, per image:

- retrieves the full object through `Arc<dyn DicomBackend>`;
- decodes frame 1 with the shared frame decoder;
- reads Gantry Angle (300A,011E), Patient Support Angle (300A,0122), RT Image
  Label (3002,0002), and the geometry: RT Image Plane (3002,000C), RT Image
  Position (3002,0012), Image Plane Pixel Spacing (3002,0011), RT Image SID
  (3002,0026), Radiation Machine SAD (3002,0022), X-Ray Image Receptor Angle
  (3002,000E), Pixel Intensity Relationship Sign (0028,1041), and Window
  Center/Width;
- sends `TaskResult::RtImageReady { tab_idx, sop_uid, image }`, or
  `RtImageFailed`, which is logged and noted in the pane overlay.

A failure never turns into `viewer.error`: the bundle stays usable. The loaded
images are kept per SOP UID in `MprViewer`, so switching beams back and forth
doesn't fetch them again.

The model type `model::RtImage2d` holds the pixels as `f32`, together with the
geometry. A pure function

```rust
fn rt_image_to_iso_plane(&RtImage2d) -> ImageToBeamMap  // pixel (col,row) → beam (u,v) mm at isocenter
```

does the mapping:

- `u = pos_x + col·Δc`, `v = pos_y − row·Δr` in the receptor plane (Y up, rows
  down);
- rotated by the receptor angle;
- scaled by `SAD / SID`, which is the same magnification the ROI shadows use.

The IEC image receptor frame rotates with the gantry but **not** with the
collimator. So the image lands directly in the pane's pre-collimation frame,
under the ROI shadows, and the aperture is rotated by the collimator angle on
top of it as now. Unit tests use synthetic geometry: centre pixel → (0,0), a
known magnification, and a 90° receptor angle.

`NON_NORMAL` images are not drawn. The overlay says so.

### 7. Drawing (`mlc_pane.rs`)

This applies only when `mlc_background == RoiProjection`. After the dark fill
and before the ROI shadows:

1. **Choose the image** from the active beam's loaded images:
   - **Static beam** (gantry constant over all control points): the image is
     shown at every control point, even if it has no gantry angle.
   - **Arc**: an image is shown only at the control point whose gantry angle is
     nearest to the image's angle (wrap-around difference). It must also be
     within half the local control-point gantry spacing, and at least 0.5°. An
     arc image without a gantry angle is never shown.
   - Patient support angle different from the control point's: not shown.
   - If several images still qualify, the first in plan order wins. No picker.
2. **Draw it** as a textured quad (`painter.add(Mesh)` with UVs; the map is
   affine). The window comes from the image's VOI if present, else the
   1st–99th percentile. Pixel Intensity Relationship Sign is applied. The
   texture is cached in `BevState` by SOP UID, and dropped on `reset()`.
3. **Overlay**: append `| RT Image: <label> (G <angle>°)`, or
   `| RT Image loading…`, or `| no RT Image at this angle` when the beam has
   images but none match this control point. Nothing is appended when the beam
   has none.

The "Image" background mode is unchanged.

## Risks

- **Image axis convention.** The sign and orientation of RT Image Position, and
  how vendors use X-Ray Image Receptor Translation (3002,000D), differ in
  practice. This is the classic flip or offset bug. The geometry is isolated in
  one pure function with tests, and the user checks it manually on a beam with
  a non-zero collimator angle. The DRR's field edge or graticule must coincide
  with the drawn jaws/MLC. If the translation turns out to matter for the test
  data, it is added in that one function.
- **Instance query volume.** Phase A now also queries instances of every RTIMAGE
  series, which can hold hundreds of portal images. That is one C-FIND per
  series with no retrieval, and it happens alongside queries the sweep already
  makes.
- **Cache generation bump.** Every cached plan is read once more on the next
  open.
- **Index invariants.** None are touched. Structures and MLC layers are not
  reordered. `rt_images` and the loaded-image map are independent.

## Steps

1. Model: `RtPlanImageRef`, `BundleRtImage`, the `assemble_bundles` step 4,
   and tests.
2. Extraction: plan references, with tests on synthetic plans (photon and
   ion).
3. Cache: `ref_images` column on `rt_plan`, `RT_SCAN_GEN` = 4, and a
   round-trip test.
4. Worker: RTIMAGE instance query into `image_locations`, kept out of `live`
   and the diff.
5. Overview: the `N RT images` line.
6. Actions: carry `rt_images` into `MprViewer`.
7. `rtimage_worker` plus the `RtImage2d` geometry and its tests.
8. MLC pane: selection, texture, drawing, overlay.
9. `cargo build`, `cargo clippy --all-targets`, `cargo test`, then a manual GUI
   test.

## Manual test checklist

- A bundle whose plan references DRRs: same label, ✓, preview, date and order
  as before. The `N RT images` line is the last line of the row, and N counts
  only the DRRs that exist in the archive.
- A bundle without referenced images, or whose referenced images are not in the
  archive: looks exactly as before.
- Portal images that reference the plan but are not in the plan's Referenced
  Reference Image Sequence: not counted, not shown, not retrieved (check the
  log).
- The View button is enabled at the same moments as before.
- MLC pane, ROIs mode, static beam: the DRR sits under the ROI shadows. Its
  field edge matches the jaws/MLC, including with a collimator rotation.
- An arc beam with DRRs at specific angles: each DRR appears only at its
  matching control point, and the overlay says "no RT Image at this angle"
  elsewhere.
- Switching to Image mode: no RT Image is drawn and the beam-plane slice is as
  before.
- An unreachable or undecodable RT Image: an overlay note only. The bundle stays
  usable.
- A second open: the plans come from the cache, and the image line appears
  right after the live query.
