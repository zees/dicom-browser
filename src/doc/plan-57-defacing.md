# Plan 57 — Defacing (pixel-level de-identification of the face)

Status: **proposed**. Extends the anonymizer of plan-33 (and its bulk-modify
sibling, plan-56) with one pixel stage: a **cut plane** that blanks the frontal
part of the head and a **dental block** that covers the teeth. The geometry is
positioned in the MPR viewer and applied by the anonymize worker to every image
instance in the same frame of reference. The output is the de-identified data set
plus the matching PS3.15 provenance — `(0028,0302) RecognizableVisualFeatures`
and CID 7050 code `113102`.

See also: `plan-33-dicom-anonymizer.md` (the engine, §8 pipeline and the
honest-claim rule this plan extends; §1.2 lists *Clean Recognizable Visual
Features* as a non-goal, which this plan partly retires),
`plan-56-bulk-modify.md` (`JobMode::Modify`), `plan-38-mr-surface-extraction.md`
(the MR body envelope the preview relies on), `plan-54-stable-viewer-tab-ids.md`
(how the anonymize tab refers back to the viewer).

---

## 1. Goal and non-goals

### 1.1 Goal

| # | Requirement | How |
|---|---|---|
| 1 | Position a plane in the 3-D data set that cuts away the frontal part of the head | `CutPlane` in patient mm, edited in the MPR viewer (§5) |
| 2 | Insert a block that covers the teeth | `DentalBlock` (oriented box) in patient mm, edited the same way |
| 3 | Write the cropped data set with the de-identified attributes | a pixel stage in the existing `Deidentifier` pipeline (§3) |
| 4 | Record the extra de-identification | `RecognizableVisualFeatures = NO`, code `113102`, a `(0012,0063)` note (§3.6) |

### 1.2 Non-goals

- **No automatic face detection or template registration** (as pydeface or
  mri_deface do). Placement is manual; a default position (§5.4) is only a start.
- **Ears and other features are not covered.** Plane and block are the whole
  tool. The operator decides whether the face is gone, using the 3-D preview, and
  the `113102` claim rests on that decision (§3.6). The tab says so.
- **Enhanced multi-frame CT/MR is refused**, not masked. Its geometry lives in
  per-frame functional groups, which the viewer does not read for image volumes
  either. Such instances fail with a clear reason (§3.2).
- **No re-encoding.** Masked instances are written uncompressed (§3.4).
- **Burned-in text** stays out of scope (`113101` *Clean Pixel Data* is not
  claimed), as in plan-33 §1.2.
- **RTSTRUCT/SEG surfaces are not clipped in v1.** They are detected and warned
  about (§4.3); clipping is phase 4.

---

## 2. The geometry is defined in patient space

### 2.1 Why not write from the viewer's volume

`ImageVolume.data` is rescaled `f32` (HU) on a lattice that may carry blank
slots for missing instances (`slice_source`). Neither round-trips to the stored
values of the original instances, and a series that is not a stack (radial,
localizer) has no volume at all. So the viewer only **authors the geometry**;
the worker applies it to each instance's own stored pixels, using that
instance's own IPP / IOP / PixelSpacing.

What this buys:

- **Every image in the frame of reference is masked correctly**, whatever its
  orientation: the 3-plane localizer, a sagittal scout, the other MR sequences of
  the session — all of which would otherwise still show the face.
- Missing slices and radial series are not special cases.
- Instances in a **different** frame of reference are detected and reported
  instead of passing through unmasked (§3.6, §4.2).

### 2.2 Types

New file `src/dicomhelper/deident/deface.rs` (dicomhelper: it decodes and
rewrites pixel data; no egui). The geometry types themselves are DICOM-free and
live in `src/model/deface.rs` so the viewer can use them.

```rust
/// Patient-space defacing geometry (LPS mm). Tied to one frame of reference.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DefaceSpec {
    pub frame_of_reference_uid: String,
    pub plane: Option<CutPlane>,
    pub block: Option<DentalBlock>,
    pub fill: FillPolicy,
}

/// Points with `normal · (p − point) > 0` are removed. `normal` is unit length
/// and points **out of** the kept part (towards the face).
pub struct CutPlane { pub point: [f64; 3], pub normal: [f64; 3] }

/// Oriented box. `axes` are orthonormal; `half` the half-extents along them.
pub struct DentalBlock { pub center: [f64; 3], pub axes: [[f64; 3]; 3], pub half: [f64; 3] }

pub enum FillPolicy {
    /// CT: the stored value of −1000 HU. Others: the smallest representable
    /// value, or PixelPaddingValue when present.
    Air,
    /// A fixed modality value (HU for CT), clamped to the representable range.
    Value(f64),
}
```

Rule: a pixel is masked when its **centre** lies on the removed side of the plane
**or** inside the block. Pixel centres, not partial coverage — simple, and the
same rule the preview uses (§5.3).

Coordinates are `f64` in patient mm. **Frame rule:** the viewer works in
MPR-local mm (patient − volume origin); the conversion to patient mm happens
exactly once, when the spec leaves the viewer (`MprViewer::deface_spec()`), and
the reverse once when a spec is loaded into it. Nothing downstream ever sees
MPR-local coordinates.

---

## 3. The pixel stage

### 3.1 Place in the pipeline

Between plan-33 §8 step 7 (custom rules) and step 8 (provenance stamp):

> **7a. Deface** — if the job carries a `DefaceSpec` and the object is an image
> whose `FrameOfReferenceUID` matches it, mask its pixel data (§3.2–3.5). The
> outcome (masked / skipped with a reason / failed) goes to the `DeidReport`
> and drives step 8.

The stage reads `FrameOfReferenceUID`, IPP and IOP **before** the profile runs
(step 1, the snapshot), because step 3/4 remaps the FoR UID; the spec carries
the *original* FoR UID. Geometry attributes themselves are `K` in the profile.

`Deidentifier::new` takes an `Option<DefaceSpec>`; `apply` stays the single
entry point, so the preview of plan-56 §5 shows the stamp changes too (it does
not show pixels).

### 3.2 Which objects are masked

| Object | Action |
|---|---|
| Single-frame image, has PixelData, IPP, IOP, PixelSpacing, FoR matches | masked |
| Same, FoR differs or is absent | **skipped**, reason recorded, no claim |
| Image missing IPP/IOP/PixelSpacing (e.g. secondary capture) | **skipped**, reason recorded, no claim |
| `NumberOfFrames > 1` with per-frame functional groups (enhanced CT/MR) | **failed**: "enhanced multi-frame is not supported for defacing" |
| Classic multi-frame with shared geometry (rare for CT/MR) | failed as above in v1 — not worth a second geometry path |
| `SamplesPerPixel ≠ 1` | skipped, reason recorded |
| Non-image objects (RTSTRUCT, RTPLAN, RTDOSE, SEG, KOS, SR, REG) | untouched by this stage; RTSTRUCT/SEG trigger the warning of §4.3 |

RTDOSE has pixels and geometry but is not anatomy; it is left untouched.

A failure fails the instance (it is not written), as any other engine error
does — writing it unmasked under a job that claims defacing would be the worst
outcome. A skip writes the instance de-identified but unmasked and unclaimed.

### 3.3 The mask

For pixel `(r, c)` of an instance with IPP `o`, row cosine `x` (column index
direction), column cosine `y`, spacing `(Δr, Δc)`:

```
p(r, c) = o + c·Δc·x + r·Δr·y
```

The plane distance `normal·(p − point)` is affine in `(r, c)`, so it is computed
incrementally per row; the box test is three affine dot products. Cost is a few
multiply-adds per pixel — negligible next to decode/IO.

Implemented as one pure function shared with the preview:

```rust
/// true = masked. Called once per pixel centre, in patient mm.
pub fn masks(spec: &DefaceSpec, p: [f64; 3]) -> bool
```

plus a row-iterator helper for speed. Keeping one predicate is what makes the
preview and the written data agree.

### 3.4 Decode and write

- Decode with `dicom-pixeldata` (`PixelDecoder::decode_pixel_data`, already used
  by `series_worker`), working on **stored** values, not rescaled ones.
- Honour `BitsAllocated` (8/16/32), `BitsStored`, `HighBit` and
  `PixelRepresentation`; masked samples are written within the `BitsStored`
  range. Bits above `HighBit` (legacy overlays in 16-bit words) are cleared in
  masked pixels too.
- Write native pixel data (`OW` for 16-bit, `OB` for 8-bit) and set the file
  meta transfer syntax to **Explicit VR Little Endian** (`1.2.840.10008.1.2.1`).
  Re-encoding to the source syntax is not attempted: `dicom-pixeldata` here
  decodes JPEG 2000 / JPEG-XL but the encode side is not wired, and the output
  is for research hand-off, where size matters less than correctness.
- **Lossy sources** keep `(0028,2110) LossyImageCompression = 01` and its ratio
  and method attributes: decoding does not undo the loss.
- `PlanarConfiguration` is irrelevant at one sample per pixel; it is removed if
  present to avoid a stale value.
- Uncompressed sources are rewritten in their own byte order via the same path,
  so there is one code path.

### 3.5 Fill value

`FillPolicy::Air` resolves per instance:

| Modality | Fill |
|---|---|
| CT | `round((−1000 − intercept) / slope)` clamped to the stored range |
| any, with `PixelPaddingValue` | that value |
| otherwise | the smallest representable stored value (0 for unsigned) |

`FillPolicy::Value(v)` maps `v` through the instance's rescale the same way. The
UI offers *Air* (default) for both plane and block; a per-shape fill is not
needed — the block sits inside the face, so with a plane present it is usually
already gone, and without one *air* in the mouth is as unidentifying as tissue.

### 3.6 Provenance — only what is true

This extends plan-33 §8 step 8 and its honest-claim rule.

**On a masked instance:**

- `(0028,0302) RecognizableVisualFeatures = NO`.
- `113102` *Clean Recognizable Visual Features Option* (scheme `DCM`) added to
  `(0012,0064)` — **only when the Basic Profile is claimed at all**
  (`method_codes()` non-empty). An option code without the profile says nothing
  true, the same reasoning plan-33 applies to every other option.
- `(0012,0063)` gets one more component: `Defaced: cut plane` /
  `Defaced: dental block` / `Defaced: cut plane and dental block`.

**On an instance in the job that was skipped or not an image:** none of the
above. Its `RecognizableVisualFeatures` is left as it was.

**Not claimed:** `113101` *Clean Pixel Data* (that option is about burned-in
text). `ImageType` is **not** changed to `DERIVED` and no `SourceImageSequence`
is added — the latter would put the original SOP UIDs straight back into the
object, and `ImageType` value 1 carries meaning (ORIGINAL/DERIVED acquisition
semantics) that some consumers key on; the provenance attributes are the right
place for this information.

`method_codes()` becomes per-instance-aware: the run report states the codes
"claimed by masked instances" and "claimed by all other instances" separately,
so the report and the data cannot drift.

---

## 4. Job-level rules

### 4.1 UIDs

Changing pixel data requires a new SOP Instance UID. **Defacing is not offered
together with *Retain UIDs*** (plan-33 §4): the run button is disabled with the
reason, like the missing destination (plan-33 §9.3). Silently forcing a new UID
under *Retain UIDs* would break that option's meaning; keeping the UID would
give two different images the same identity.

### 4.2 Coverage check before the run

The tab knows the scope's series but not every instance's FoR UID until the
files are retrieved. Once the scope fetch completes, a cheap header pass
(stop before PixelData, as `rt_bundle_worker::extract` does) classifies each
image instance per §3.2 and the tab shows:

```
Defacing   ✔ 412 images in FoR …3.7 will be masked
           ⚠ 2 images in another frame of reference will NOT be masked  [list]
           ✖ 1 enhanced multi-frame instance will fail                  [list]
```

Warnings do not block; failures do not block either (they are reported per
instance, as today), but the confirmation dialog repeats both counts.

### 4.3 Surface-bearing RT objects

An RTSTRUCT External/BODY contour or a skin SEG reconstructs the face in 3-D
without any image pixels. v1 **warns** when the scope contains an RTSTRUCT or
SEG referencing the defaced frame of reference:

> ⚠ The scope contains 1 RTSTRUCT and 0 SEG in this frame of reference. Their
> contours are not clipped and may still show the face. Deselect them or review
> the output.

Phase 4 adds clipping with the same `masks` predicate: contour points on the
removed side are cut (closed polygons are clipped against the plane and box),
SEG voxels set to 0. This is deliberately later: clipping contours changes
clinically meaningful geometry, and the right behaviour (clip vs. drop the
External ROI) needs its own decision.

### 4.4 Job modes and destinations

- Only in `JobMode::Deidentify`. In `JobMode::Modify` (plan-56) nothing is
  claimed by design, and a pixel edit with no provenance is not something the
  bulk-modify tool should do quietly.
- All destinations are allowed. For **Replace the originals** the confirmation
  adds: "Pixel data will be overwritten; the originals go to the recycle bin."
  The existing full-scope / recycle-bin / re-index rules are unchanged.
- The spec is **not** stored in a saved de-ident profile — it belongs to one
  patient. Workspace persistence is left for later (§9).

---

## 5. Authoring in the MPR viewer

### 5.1 Tool state

New file `src/ui/mpr_viewer/deface.rs` holding a `DefaceTool` on `MprViewer`:

```rust
pub struct DefaceTool {
    pub active: bool,
    pub plane: Option<CutPlane>,   // MPR-local mm while in the viewer
    pub block: Option<DentalBlock>,
    pub preview: bool,
    drag: Option<DefaceDrag>,      // which handle is held
}
```

Enabled only for a CT or MR primary volume with an IOP. The viewer needs the
primary series' `FrameOfReferenceUID`, which it does not carry today: the series
worker reads it from the first instance's header and passes it with the volume
(`MprVolumeReady` / the series viewer total), stored next to the volume origin.

### 5.2 Interaction

Reuses the endpoint-drag pattern of the distance/angle tools
(`geometry_drag` in `viewport_render/input.rs`) and draws in
`viewport_render/cells.rs` next to the geometry overlay.

| View | Plane | Block |
|---|---|---|
| Sagittal | line with two end handles; drag line = translate along normal, drag handle = tilt about the L-R axis; removed side hatched | rectangle of the box's intersection; drag edges = resize, drag inside = move, corner handle = tilt about L-R (to follow the occlusal plane) |
| Axial | intersection line, same handles (tilt about the S-I axis) | intersection rectangle, edges and move |
| Coronal | intersection line (display only when nearly parallel) | intersection rectangle, edges and move |
| 3-D | translucent quad clipped to the volume bounds | wireframe box |

A shape not intersecting the current slice draws nothing in that viewport. The
sidebar (a new compact renderer in `info_pane/`) has: *Add plane* / *Add block* /
*Remove*, fill policy, *Preview*, numeric read-outs (point, normal angles, box
size in mm) for fine adjustment, and the action button of §6.

egui rule from CLAUDE.md: handle hits are collected during drawing and the
tool state is mutated after the closures return.

### 5.3 Preview

*Preview* applies `masks` (§3.3) to a **copy** of the displayed volume — voxel
centres in patient mm, filled with the air value in HU — and points the 2-D
views and the 3-D surface extraction at the copy. The CT iso-surface and the MR
body envelope (plan-38) rebuild from it, so the operator sees the face (or its
absence) directly. Turning preview off drops the copy.

The copy is rebuilt on drag release, not per frame; for a 512×512×300 CT that
is a sub-second pass on a worker thread (`TaskResult` back, as every slow path).
The original volume is never modified — structures, DVH and every side-array
keyed by the volume stay valid.

### 5.4 Default placement

*Add plane* places it on the sagittal view perpendicular to the A-P axis, at
the anterior end of the body envelope minus 40 mm (CT: the −500 HU iso-surface
bounding box; MR: the plan-38 envelope), normal pointing anterior. *Add block*
centres a 70 × 40 × 35 mm box (L-R × A-P × S-I) at 75 % of the way from the
head's superior end to the chin along S-I, 20 mm behind the anterior skin.
These are a start, never a claim; the operator moves them.

---

## 6. Hand-off: viewer → anonymize tab

The viewer action **Anonymize study with defacing…** (sidebar button, enabled
when at least one shape exists):

1. Builds the `DefaceSpec` in patient mm (§2.2) with the primary series'
   original FoR UID.
2. Opens the Anonymize tab for the **study** of the primary series through the
   existing `handle_anonymize` path (`prepare_scope_fetch`), so the scope tree,
   destinations and profiles are exactly those of a tree-opened tab.
3. Attaches the spec and the viewer's `TabId` to the new tab.

The anonymize tab gains a **Defacing** section:

```
 Defacing   Cut plane ✔   Dental block ✔   Fill: air      [Show in viewer] [Re-read from viewer] [Remove]
            ✔ 412 images will be masked · ⚠ 2 not in this frame of reference · ⚠ 1 RTSTRUCT not clipped
```

- *Show in viewer* activates the viewer tab by `TabId` (`tab_idx_by_id`);
  disabled with "viewer tab closed" when it resolves to `None`.
- *Re-read from viewer* copies the current spec again. The tab never reads the
  viewer live: the spec in the request is the one the operator confirmed.
- A tab opened from the tree has no Defacing section; v1 has no way to author
  geometry from the anonymize tab itself.

`AnonymizeRequest` gets `deface: Option<DefaceSpec>`; `build_engine` passes it
to `Deidentifier::new`.

---

## 7. Report

`DeidReport` gains `deface: DefaceOutcome` (`NotApplicable | Masked { pixels } |
Skipped(reason) | Failed(reason)`). `RunReport` aggregates it into a *Defacing*
section of the Markdown report:

- the geometry (point/normal, box centre/axes/size, fill) — in patient mm; it
  is not PHI and documents what was done;
- masked / skipped / failed instance counts, skips grouped by reason;
- the codes claimed by masked instances vs. the rest (§3.6);
- the RTSTRUCT/SEG warning of §4.3 if it applied.

As in plan-33, no attribute values and no UID mapping; failed instances are named
by original SOP UID.

---

## 8. Where the code lives

| File | Layer | Contents |
|---|---|---|
| `src/model/deface.rs` | model | `DefaceSpec`, `CutPlane`, `DentalBlock`, `FillPolicy`, `masks()`, row iterator, MPR-local ↔ patient conversion helpers |
| `src/dicomhelper/deident/deface.rs` | dicomhelper | classify (§3.2), decode, mask, write native, fill resolution, stamp additions |
| `src/dicomhelper/deident/mod.rs` | dicomhelper | step 7a, snapshot of FoR/IPP/IOP, `method_codes` per instance |
| `src/dicomhelper/deident/report.rs` | dicomhelper | `DefaceOutcome`, report section |
| `src/app/anonymize_worker.rs` | app | pass the spec; coverage header pass (§4.2) |
| `src/ui/anonymize_tab.rs` | ui | Defacing section, Retain-UIDs lock, confirmation text |
| `src/ui/mpr_viewer/deface.rs` | ui | `DefaceTool`, hit-testing, drag handling |
| `src/ui/mpr_viewer/viewport_render/{cells,input}.rs` | ui | overlays and handles |
| `src/ui/mpr_viewer/three_d/` | ui | quad + wireframe overlay; surface from the preview copy |
| `src/ui/mpr_viewer/info_pane/` | ui | sidebar renderer |
| `src/app/series_worker.rs` | app | carry the primary series' FoR UID to the viewer |

`tools/check-layering.sh` holds: no `open_file` in `ui/`, `model/` stays
DICOM-free (the geometry types are plain numbers).

---

## 9. Phasing

| Phase | Deliverable | Reviewable on its own |
|---|---|---|
| 1 | `model/deface.rs` + `deident/deface.rs` + step 7a + stamp + report, tests §10 | yes — headless |
| 2 | Worker/tab wiring: `AnonymizeRequest.deface`, Retain-UIDs lock, coverage pass, Defacing section (spec loadable from a JSON file behind a debug flag, so phase 2 is testable before the viewer tool exists) | yes |
| 3 | Viewer tool: state, 2-D overlays and handles, 3-D overlay, preview, default placement, hand-off action, FoR plumbing | first full GUI flow |
| 4 | *Optional:* RTSTRUCT/SEG clipping (§4.3); spec in workspaces; enhanced multi-frame | |

The pixel engine is where data-safety risk sits, and phases 1–2 test it without
the GUI.

---

## 10. Tests

Machine-independent, synthetic in-memory objects, no fixture paths (CLAUDE.md).

| # | Test | Asserts |
|---|---|---|
| 1 | `plane_side` | pixel centres on the normal side are masked, the others untouched; a pixel exactly on the plane is kept |
| 2 | `box_inside` | oriented (rotated) box masks exactly the centres inside it |
| 3 | `tilted_localizer` | a sagittal and a coronal single-frame image in the same FoR are masked consistently with an axial one (same patient point ⇒ same decision) |
| 4 | `signed_unsigned_fill` | CT with intercept −1024 / unsigned and intercept 0 / signed both fill with stored −1000 HU; a value outside the range clamps |
| 5 | `bits_stored` | 12-of-16 data: masked samples within 12 bits, bits above HighBit cleared in masked pixels only |
| 6 | `padding_value` | MR with PixelPaddingValue fills with it |
| 7 | `compressed_to_native` | an encapsulated source is written native, transfer syntax updated in meta, pixels as expected. Needs an encoder usable in-test (RLE Lossless is simple enough to hand-encode a tiny frame); if that proves impractical, this falls back to manual checklist item 8 with a compressed source |
| 8 | `lossy_flag_kept` | `LossyImageCompression = 01` survives |
| 9 | `other_for_skipped` | FoR mismatch ⇒ pixels byte-identical, no `113102`, `RecognizableVisualFeatures` unchanged, skip reason recorded |
| 10 | `enhanced_fails` | multi-frame with per-frame groups ⇒ instance fails, nothing written |
| 11 | `stamp_masked` | masked instance: `RecognizableVisualFeatures = NO`, `113102` present, `(0012,0063)` names the shapes |
| 12 | `no_claim_without_profile` | settings that void the Basic Profile ⇒ pixels masked, but no `(0012,0064)` and no `113102` |
| 13 | `retain_uids_rejected` | `Deidentifier::new` with Retain UIDs and a spec returns an error |
| 14 | `for_snapshot_before_remap` | spec FoR matches the **original** UID although step 4 remaps it |
| 15 | `frame_conversion_roundtrip` | MPR-local → patient → MPR-local is identity; patient spec ≠ local spec when the origin is non-zero |
| 16 | `report_section` | report lists counts and geometry, no attribute values |
| 17 | `preview_matches_writer` | volume preview and per-instance masking agree on every voxel of a small synthetic stack |

---

## 11. Settled decisions

| Decision | Where |
|---|---|
| Geometry is authored in the viewer but applied per instance in patient space, never written from `ImageVolume` | §2.1 |
| Masking rule is "pixel centre on the removed side or inside the box"; one shared predicate for writer and preview | §2.2, §3.3, §5.3 |
| Unsupported images are skipped (written unmasked, unclaimed) or failed (enhanced multi-frame: not written) — never written as if masked | §3.2 |
| Output is uncompressed Explicit VR LE; lossy flags kept | §3.4 |
| Claim `113102` and `RecognizableVisualFeatures = NO` only on masked instances and only with the Basic Profile; never `113101` | §3.6 |
| `ImageType` unchanged, no `SourceImageSequence` (would re-insert original UIDs) | §3.6 |
| Defacing excludes *Retain UIDs* | §4.1 |
| RTSTRUCT/SEG: warn in v1, clip in phase 4 | §4.3 |
| Only in `JobMode::Deidentify`; spec not part of saved profiles | §4.4 |
| The anonymize tab copies the spec at hand-off and on explicit re-read; links back by `TabId` | §6 |

---

## 12. Manual GUI checklist

1. Open a head CT in the MPR viewer → enable the defacing tool → *Add plane*:
   it appears anterior to the face in the sagittal view, its intersection in the
   axial view, the quad in 3-D.
2. Drag the plane line and tilt handle in sagittal and axial: all views and the
   3-D quad follow; the hatched side is the face side.
3. *Add block*: box rectangles appear in all three views around the teeth; resize
   by edges, move by dragging inside, tilt in sagittal; wireframe follows in 3-D.
4. *Preview* on: 2-D views show the removed region as air, the 3-D skin surface
   has no face; off: original back; structures and DVH unaffected throughout.
5. Repeat 1–4 on a head MR: the preview surface is the plan-38 envelope.
6. *Anonymize study with defacing…* opens the Anonymize tab for the study with
   the Defacing section filled; counts appear after the fetch.
7. Select *Retain UIDs*: the run button is disabled and says why.
8. Run to a folder; open the output: the CT and its localizer show the cut and
   the block in every orientation; `(0028,0302) = NO`, `(0012,0064)` contains
   `113102`, `(0012,0063)` names the shapes; transfer syntax is Explicit VR LE.
9. Include a series in another frame of reference: the tab warns before the run;
   in the output it is unmasked and carries no `113102`; the report lists it.
10. Include an RTSTRUCT with an External ROI: the tab warns; the report repeats it.
11. *Show in viewer* jumps to the viewer tab; close the viewer, the button
    disables; *Re-read from viewer* after moving the plane updates the summary.
12. *Replace the originals* on a folder source: the confirmation mentions pixel
    data and the recycle bin; afterwards the tree shows the defaced images.
13. Save run report: the *Defacing* section has the geometry, counts and codes,
    and no attribute values.

---

## 13. Documentation to update

- `doc/tools.md` — Anonymizer section: *Defacing*, how to position, what is and
  is not covered (ears, RT surfaces in v1, enhanced multi-frame).
- `doc/dcs/01_overview.md` §1.6 and `doc/dcs/08_security.md` §8.4.4 — add
  *Clean Recognizable Visual Features Option* (operator-positioned, image IODs
  with plane geometry only) to the supported options.
- plan-33 §1.2 — point to this plan for the retired part of the non-goal.
- `CHANGELOG.md`.
