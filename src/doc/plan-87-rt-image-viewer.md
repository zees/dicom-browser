# Plan 87 — RT Image set viewer

Status: **proposed**.

## Goal

A series of RT Images (DRRs, portal images, simulator and fluence images) opens
in a viewer built for **independent projection images**, not in the MPR.

Today `series_viewer("RTIMAGE")` returns `SeriesViewer::ImageStack`
(`backend/modality.rs`), so the series is decoded into an MPR volume. The
stack-grid mode (plan-82) does not help, because it shows Z slots of that same
volume. Neither view makes sense for this data:

- Each RT Image is its **own projection**, with its own geometry: gantry, couch and
  collimator angle, SID, receptor position and angle. The images do not
  lie on a common lattice, and usually carry no `ImagePositionPatient` /
  `ImageOrientationPatient` at all. Building them into a volume, and labelling
  grid cells with a Z coordinate, produces something that looks like data but has
  no meaning.
- What a reader wants to know is *which beam, which kind of image, which angles,
  which field*. None of that is visible in the MPR.

### Decided up front

| Question | Decision |
|---|---|
| Home | A **new tab variant** `TabContent::RtImages`, with its own viewer `ui::rt_image_viewer`. It is not a mode of the MPR tab (plan-82's reason for a mode, "a cell is a Z slot of the volume we already have", does not hold: there is no volume) and not part of the radial viewer (it has no common axis). |
| Routing | **By modality, at open time.** `RTIMAGE` → `SeriesViewer::RtImageSet`. Modality is in the index, so unlike radial detection (plan `radial_series`), no frames have to arrive before the decision. The MPR is never started. |
| Layout | **Filmstrip + main view.** A vertical list of thumbnails with labels on the left, one large image on the right. |
| Order | **Beam, then image kind, then InstanceNumber.** Images without a beam reference come last. A header toggle switches to *by gantry angle* or *series order*. Display-only: images are addressed by SOP UID. |
| Overlay | **The field from the image's own Exposure Sequence** (jaws + MLC), plus the isocentre/beam-axis crosshair. No RT Plan needed. Default on, with a toggle. |
| Frames | v1 shows **frame 1**, and its label says `frame 1 / N` when there are more. Cine playback is a follow-up (§9). |
| v1 scope | RTIMAGE series only. CR/DX/MG/XA and DRR↔portal pairing are follow-ups. |

### Out of scope (v1)

- Other projection modalities (CR, DX, MG, XA, IO). They get stacked today in the
  same way, but routing them needs a decision per modality (some XA *is* a
  rotational sweep), so it gets its own step (§9 item 2).
- Opening a single RT Image *instance* in this viewer. Instance-level menus stay
  as they are (§9 item 4).
- Loading the referenced RT Plan. The overlay uses only what the RT Image
  carries (§9 item 3).
- Multi-frame playback (§9 item 1).

---

## 1. Routing

- `backend/modality.rs`: new `SeriesViewer::RtImageSet`. `series_viewer` returns
  it for `is_rtimage(modality)`, which is split out of the current
  `is_image_modality(..) || is_rtimage(..)` arm. The comment there, which explains
  why RTIMAGE is not in `is_image_modality`, stays.
- `view_series` (`tree_actions/viewer_open.rs`): a `RtImageSet` arm calls a new
  `open_rt_image_set(pi, si, ri)`. The `Some(viewer) =>` per-instance arm must
  not catch it. That arm is for one-instance viewers, and this is a series
  viewer.
- The `default_series_view` (Grid) setting does not apply. It is a setting for
  *image stacks*.
- Every other caller that asks `series_viewer(..) == ImageStack` (context-menu
  entries, workspace, thumbnails) is checked. An RT Image series must not offer
  *Open in MPR* or *Grid* any more. It offers *Open RT Images* instead.
- The tree's series thumbnail can stay as it is: it renders one image and
  never builds a volume.

**Dedup.** A series may only be open once. `open_mpr_on` currently dedups only
against `TabContent::Mpr`. It misses `Radial`, even though `Radial`'s doc comment
says it shares the key, so reopening a radial series opens a second tab. Add one
helper, `series_tab_open(series_uid) -> Option<usize>`, that covers `Mpr`,
`Radial` and `RtImages`, and use it in both open paths. This fixes the radial
case as a side effect.

## 2. Loading

New worker `app/rt_image_set_worker.rs`, on the same pattern as
`rtimage_worker.rs`:

1. `backend.get_series_objects_with_total(study, series, ..)` streams the
   **whole** objects. Unlike the MPR path, the header *is* the payload here (the
   Exposure Sequence, beam reference and angles), so a stop-tag fetch is not
   enough.
2. For each object: decode frame 1, parse the header (§3), and send
   `TaskResult::RtImageSetItem { tab_id, item: Box<RtImageItem> }` or
   `RtImageSetItemFailed { tab_id, sop_uid, error }`. `RtImageSetTotal` is sent
   first, once the total is known.
3. `RtImageSetDone { tab_id }` at the end.

The messages carry `TabId`, and a closed tab drops them (invariant). This is not
the streamed-frame path: the worker sends neither `SeriesViewerTotal` /
`SeriesViewerDone` nor `MprVolumeReady`.

The viewer fills in as images arrive: the filmstrip grows, and the first one that
arrives is selected until the user picks one. A failed image becomes a
filmstrip entry with the error, never the tab's error.

Memory: one `f32` frame per image, plus a thumbnail texture. An EPID image is
about 1–4 MPixel, so 4–16 MB each. That is fine for the usual tens of images. A
series with more than ~200 images logs a `warn!`; nothing is capped in v1.

## 3. Model and parsing

The project convention is that DICOM parsers live in `dicomhelper`, and `model`
stays free of dicom-rs. Today `rt_image_from_object` sits in
`app/rtimage_worker.rs`, so this plan moves the header part out:

- **`dicomhelper::rt::image::parse_rt_image_header(obj) -> RtImageHeader`**
  (new). This holds everything `rt_image_from_object` reads today (label, plane,
  position, spacing, SID, SAD, receptor angle, gantry and couch angle), plus:
  - `image_kind: RtImageKind`: Image Type (0008,0008) value 3, `DRR` /
    `PORTAL` / `SIMULATOR` / `RADIOGRAPH` / `BLANK` / `FLUENCE`, and
    `Other(String)` for anything else (kept as written, shown as written).
  - `description` (RT Image Description, 3002,0004)
  - `collimator_angle_deg` (Beam Limiting Device Angle, 300A,0120)
  - `referenced_beam_number` (300C,0006), `fraction_number` (3002,0029)
  - `instance_number`, `number_of_frames`, `acquisition_date_time` (for sorting
    and labels)
  - `exposures: Vec<RtImageExposure>` from the Exposure Sequence (3002,0030):
    `meterset` (3002,0032), `kvp`, `exposure_time_ms`, and `bld: RtImageBld`.
    `RtImageBld` holds jaws `x` / `y` (`Option<[f32; 2]>`) and
    `mlc: Option<(RtMlcDefinition, Vec<Option<Vec<f32>>>)>`. The second part is
    the leaf positions per layer, parallel to `layers`.
- In an RT Image, the BLD items carry boundaries **and** positions in the same
  item (`RTBeamLimitingDeviceType`, `NumberOfLeafJawPairs`,
  `LeafPositionBoundaries`, `LeafJawPositions`). In the plan they are split into
  a definition sequence and a control-point sequence. Reuse `split_mlc_type`,
  `sorted_pair` and the layer ordering from `dicomhelper::rt::plan`, made
  `pub(super)`. Do not write a second copy: the dual-layer handling (plan-28) is
  exactly what would drift.
- `RtImage2d` (model) becomes `header: RtImageHeader` + `pixels` + `window` +
  `invert`. The fields `mlc_pane` reads move behind `header`. The pixel decoding
  and the percentile window stay in the app (they use `frame_decode`), and so
  `rt_image_from_object` shrinks to decode + `parse_rt_image_header`. Plan-53's
  loader and this one share it.
- Parsing is lenient: a missing Exposure Sequence, missing boundaries for an
  MLC item, or a non-numeric angle log at `debug!` and leave the field `None`.
  An MLC item whose boundaries do not fit its pair count is dropped (the same
  rule as the plan parser), so an aperture is never drawn from mismatched data.

`RtImageItem` (what the viewer holds per image) = `Arc<RtImage2d>` + the
thumbnail, built off the UI thread. It is the same windowed grey as
`rt_image_color`, downscaled to fit 128 px.

## 4. Geometry of the overlay

Everything goes through the **isocentre plane in the gantry frame before the
collimator rotation**, the frame `rt_image_to_iso_plane` already maps pixels into
(plan-53):

```text
BLD (x, y) mm at iso  ──rotate by collimator angle──▶  gantry (u, v) mm at iso
gantry (u, v)         ──ImageToBeamMap⁻¹──────────────▶ pixel (col, row)
```

- `ImageToBeamMap::inverse()` is new (a 2×2 affine inverse; `None` when it is
  singular). The pixel-spacing and SID/SAD scaling are already in the forward
  map, so the overlay picks up magnification for free.
- The collimator rotation is the one `mlc_pane` applies (`cos_c`/`sin_c`
  around `projection.collimator_angle_deg`). Factor it into
  `model::rt_image::bld_to_gantry(angle_deg, [x, y])`, and have `mlc_pane` call
  it as well, so the two pictures cannot disagree about its sign.
- The **beam axis** is gantry `(0, 0)`, drawn as a crosshair. With no RT Image
  Position, `rt_image_to_iso_plane` centres the image on the axis, so the
  crosshair falls on the image centre. That is exactly what the standard says to
  assume.
- `NON_NORMAL` images (`rt_image_to_iso_plane` returns `None`) get no overlay
  and no mm readout. The overlay line says *not normal to the beam*.

**What is drawn**, per exposure, in one colour. Following `mlc_pane`'s decision,
a stacked MLC reads as one collimator, and the overlay line names the layer
count:

- the jaw rectangle (X × Y);
- per MLC layer, the leaf-tip outline: for each leaf pair, the A and B tips
  across that pair's boundary interval, joined into the stepped outline, clipped
  to the jaws. On a dual-layer MLC the *delivered* aperture is the
  **intersection** of the layers (invariant). v1 draws each layer's outline and
  does not fill anything, so it makes no union-or-intersection claim. A filled
  aperture must use the intersection.
- With two or more exposures (a double-exposure portal image: open field +
  treatment field), each exposure gets its own dash pattern, and the overlay
  line lists them with their meterset.

## 5. The viewer

`ui/rt_image_viewer.rs`, `RtImageViewer`:

**Filmstrip** (left, resizable, about 180 px):

- One row per image: thumbnail, then two text lines.
  - Line 1: `Beam 3 · PORTAL` (or the RT Image Label when there is no beam
    reference)
  - Line 2: `G 180° · C 0° · T 0° · 12.0 MU`
- Group headers when sorted by beam (`Beam 3 "LAO 45"`). The beam name is not
  in the RT Image, so the header shows the number plus the RT Image Label of the
  first image in the group.
- Loading placeholders up to the total; failed images in red with the error as
  a tooltip.
- ↑/↓ and the mouse wheel over the strip move the selection.

**Main view** (right):

- The selected image, fitted, with aspect from Image Plane Pixel Spacing
  (non-square pixels keep their shape). **W/L by right-drag**, as in the MPR,
  per image (DRR and portal ranges have nothing in common). It starts at the
  image's own VOI or the percentile window (`RtImage2d::window`), and *Reset W/L*
  returns to that. Ctrl+wheel zoom about the pointer, left-drag pan, *Fit*.
- The field overlay (§4), with a header toggle (default on).
- Corner text: top left, label, kind and description; top right, gantry,
  collimator and couch angle, SID, receptor angle; bottom left,
  `frame 1 / N` and the image's position in the strip.
- Hover readout: pixel value, plus `(u, v)` mm at the isocentre when the image
  is normal to the beam.

**Header**: patient, series description, the sort selector
(*Beam / Gantry / Series order*), the overlay toggle.

State is mutated after the closures return (the snapshot + deferred-changes
pattern), and ids come from `id_salt` keyed by SOP UID.

## 6. Workspaces

New `TabKind::RtImages` (serde `rt_images`). A recipe holds the study and series
UID; it does not need a SOP UID. Restore calls the same `open_rt_image_set` path.
`TabKind::Series` cannot be reused: restore does not know the modality, so it
would start the MPR. Saved view state: the selected SOP UID, the sort and the
overlay toggle. A selected UID that is missing on restore falls back to the
first image. An older build that reads a workspace with this kind skips that
tab. Check that this is what serde does with an unknown variant in the recipe
list; if not, make the field `#[serde(other)]`-tolerant.

## 7. Where the code goes

| Piece | Location |
|---|---|
| `SeriesViewer::RtImageSet`, routing | `src/backend/modality.rs` |
| `open_rt_image_set`, `series_tab_open` dedup helper | `src/app/tree_actions/viewer_open.rs` (dedup used by `deface_actions::open_mpr_on` too) |
| `TabContent::RtImages { series_uid, provenance, viewer }` | `src/app/types.rs`; wiring in `tabs/tab_content_view.rs`, `instance_tab_strip.rs`, `workspace_ops.rs` |
| Worker + `TaskResult::RtImageSet*` | new `src/app/rt_image_set_worker.rs`, `src/app/types.rs`, `src/app/task_handler/` |
| `parse_rt_image_header`, exposure/BLD parsing | new `src/dicomhelper/rt/image.rs` (shared helpers from `rt/plan.rs`) |
| `RtImageHeader`, `RtImageKind`, `RtImageExposure`, `RtImageBld`; `ImageToBeamMap::inverse`, `bld_to_gantry`, aperture outline in pixel coords | `src/model/rt_image.rs` |
| `rt_image_from_object` slimmed to decode + header | `src/app/rtimage_worker.rs` |
| Viewer | new `src/ui/rt_image_viewer.rs` (pure ordering / label / outline helpers at the top, unit-tested) |
| `TabKind::RtImages` | `src/workspace/mod.rs`, `src/app/workspace_restore.rs` |

## 8. Tests (unit, machine-independent)

Synthetic objects built in memory, as the `rt/plan.rs` tests do:

- **Routing:** `series_viewer("RTIMAGE")` is `RtImageSet`, case-insensitively;
  `CT` stays `ImageStack`.
- **Header:** every field above from a full object; Image Type value 3 mapped,
  unknown kept as `Other`; missing optional attributes give `None`, not a panic.
- **Exposure / BLD:** single-layer MLCX + ASYMX/ASYMY; MLCY; dual-layer
  `MLCX1`/`MLCX2` keeps two layers in the parser's order; an MLC item with
  too few boundaries is dropped; two exposures stay two.
- **Geometry:** `inverse` round-trips `map` (with receptor angle and SID ≠ SAD);
  `bld_to_gantry` at 0°/90°/270° matches the rotation `mlc_pane` applied
  before the refactor (same inputs, same outputs); a symmetric 10×10 cm field at
  collimator 0, SID 1500, SAD 1000, 0.4 mm spacing lands at the expected pixel
  rectangle centred on the image; `NON_NORMAL` gives no outline.
- **Order:** beam → kind (DRR before PORTAL) → InstanceNumber; no-beam images
  last; gantry sort wraps sensibly (by angle 0…360); series order = InstanceNumber.
- **Dedup:** `series_tab_open` finds `Mpr`, `Radial` and `RtImages` tabs by
  series UID.
- **Workspace:** `TabKind::RtImages` recipe round-trip; a stale selected UID
  falls back to the first image.
- **Regression:** the plan-53 tests (`rt_image_to_iso_plane`, `image_shown_at`)
  pass unchanged after `RtImage2d` grows its `header`.

## 9. Follow-ups (not v1)

1. **Cine.** A multi-frame RT Image (EPID cine, integrated vs. per-segment
   frames) plays its frames inside the main view. Reuse the radial viewer's
   playback (`tick_playback`, raw-wheel stepping). This is the one place where
   RT Image frames *are* related in time.
2. **Other projection modalities.** CR/DX/MG/IO, and XA without a rotational
   sweep, open here (or in a generic sibling without the RT overlay) instead of
   the MPR. This needs its own routing decision: per modality, or from the
   frames once they are in (as strict as `detect_radial`: no IPP/IOP, or no
   consistent stack).
3. **With the plan.** When the series' Referenced RT Plan is reachable
   (`RtImageLocations` / the bundle, plan-57), show the beam name in the group
   header and draw the plan's aperture at the matching control point next to the
   image's own: a planned vs. imaged field check.
4. **Instance entry.** *View RT Image* on a single instance opens this viewer
   with that instance selected (and loads the rest of the series lazily).
5. **DRR ↔ portal pairing.** Side-by-side (or a flicker/blend) of a beam's DRR
   and its portal image on a shared iso-plane mm frame, with linked zoom and pan.
6. Open the series from the RT bundle viewer's RT Image entries.

## 10. Manual test checklist (for the user)

Test data: the reference RT Image series (`.claude/skills/find-test-data/datasets.local.md`,
or the ARIA series this plan was raised on).

1. Double-click / *View* an RTIMAGE series: a tab opens with the filmstrip and
   the main view. No MPR placeholder or "building volume" appears at any point,
   and the context menu offers no MPR/Grid entry for the series.
2. Images appear in the strip as they load; the first is selected. Total count
   matches the series.
3. Default order: grouped by beam, DRR before portal within a beam. Switch to
   *Gantry* and *Series order*: order changes, selection stays on the same
   image.
4. Each row reads beam, kind, gantry/collimator/couch angle and MU, and matches the
   attribute viewer for that instance.
5. Portal image: the jaw rectangle and MLC outline sit on the field edge visible
   in the image. For a beam with a collimator angle, the outline is rotated the
   same way as in the RT bundle's MLC pane for that beam.
6. DRR with collimator ≠ 0: outline rotated accordingly, crosshair on the beam
   axis.
7. A double-exposure portal image (if present): two outlines, two meterset
   entries.
8. Right-drag W/L on one image, select another and come back: each kept its
   own; *Reset W/L* restores the initial window. Zoom/pan/*Fit* work.
9. Hover: pixel value and iso-plane mm; a `NON_NORMAL` image shows the note and
   no mm.
10. Re-open the same series from the tree: the existing tab comes forward (also
    try a radial series twice: one tab).
11. Save a workspace with the tab on some image, reload: same tab, same image,
    sort and overlay state.
12. RT bundle tab, MLC pane in ROI mode: the DRR under the ROI shadows is
    unchanged (plan-53 regression).
