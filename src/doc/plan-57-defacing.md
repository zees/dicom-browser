# Plan 57 — Defacing (pixel-level de-identification of the face)

Status: **implemented** (phases 1–4; see §14 for where the code departs from the text). Extends the anonymizer of plan-33 (and its bulk-modify
sibling, plan-56) with a defacing stage: a **cut plane** that removes the frontal
part of the head and a **dental block** that covers the teeth. The geometry is
positioned in the MPR viewer and applied by the anonymize worker to **every
image series of the job** — CT, MR, PET, localizers — and, consistently, to the
RTSTRUCT contours and SEG masks in the same space. A study with several frames
of reference is covered through rigid registrations or a geometry per frame
(§4.4). The output is the de-identified data set plus the matching PS3.15
provenance — `(0028,0302) RecognizableVisualFeatures` and CID 7050 code `113102`.

See also: `plan-33-dicom-anonymizer.md` (the engine, §8 pipeline and the
honest-claim rule this plan extends; §1.2 lists *Clean Recognizable Visual
Features* as a non-goal, which this plan partly retires),
`plan-56-bulk-modify.md` (`JobMode::Modify`), `plan-38-mr-surface-extraction.md`
(the MR body envelope the preview relies on), `plan-44-registration-graph.md`
and `app/for_graph.rs` (the rigid frame-of-reference graph §4.4 reuses),
`plan-48-contour-xor-holes.md` (the contour hole convention §4.3 relies on),
`plan-54-stable-viewer-tab-ids.md` (how tabs refer to each other).

---

## 1. Goal and non-goals

### 1.1 Goal

| # | Requirement | How |
|---|---|---|
| 1 | Position a plane in the 3-D data set that cuts away the frontal part of the head | `CutPlane` in patient mm, edited in the MPR viewer (§5) |
| 2 | Insert a block that covers the teeth | `DentalBlock` (oriented box) in patient mm, edited the same way |
| 3 | Write the cropped data set with the de-identified attributes | a pixel stage in the existing `Deidentifier` pipeline (§3) |
| 4 | Every image series of the study, whatever its modality and frame of reference | one geometry per frame of reference, carried across by rigid REG or authored per frame (§4.4) |
| 5 | Geometry derived from the images is cut the same way | RTSTRUCT contours and SEG masks are clipped with the same predicate (§4.3) |
| 6 | Record the extra de-identification | `RecognizableVisualFeatures = NO`, code `113102`, a `(0012,0063)` note (§3.6) |

### 1.2 Non-goals

- **No automatic face detection or template registration** (as pydeface or
  mri_deface do). Placement is manual; a default position (§5.4) is only a start.
- **No automatic image registration.** Geometry crosses frames of reference only
  over a rigid REG the data already carries (§4.4); otherwise the operator
  positions it again in that frame.
- **Deformable registrations are not used** to carry geometry: a plane is not a
  plane after a deformation field. Such frames are treated as unconnected.
- **Ears and other features are not covered.** Plane and block are the whole
  tool. The operator decides whether the face is gone, using the 3-D preview, and
  the `113102` claim rests on that decision (§3.6). The tab says so.
- **Enhanced multi-frame CT/MR/PET is refused**, not masked. Its geometry lives in
  per-frame functional groups, which the viewer does not read for image volumes
  either. Such instances fail with a clear reason (§3.2). (SEG, which is always
  multi-frame, *is* handled — §4.3.)
- **No re-encoding.** Masked instances are written uncompressed (§3.4).
- **Burned-in text** stays out of scope (`113101` *Clean Pixel Data* is not
  claimed), as in plan-33 §1.2.
- **RTDOSE is not modified**: a dose grid is not anatomy, and its DVH sequence
  is numeric.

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

- **Every image in a frame of reference is masked correctly**, whatever its
  orientation: the 3-plane localizer, a sagittal scout, the PET of a PET/CT,
  the other MR sequences of a session — all of which would otherwise still show
  the face.
- Missing slices and radial series are not special cases.
- RTSTRUCT and SEG are clipped by the *same* predicate (§4.3).
- Instances in a frame of reference the job does not cover are detected and
  must be resolved before the run (§4.4).

### 2.2 Types

The geometry types are DICOM-free and live in `src/model/deface.rs`, so the
viewer can use them. The DICOM side (decode, mask, clip, write) lives in
`src/dicomhelper/deident/deface.rs` and `deface_rt.rs`.

```rust
/// Patient-space defacing geometry (LPS mm) in one frame of reference.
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
    /// CT: the stored value of −1000 HU. Others: PixelPaddingValue when
    /// present, else the smallest representable stored value.
    Air,
    /// A fixed modality value (HU for CT), clamped to the representable range.
    Value(f64),
}

/// What the job applies, per frame of reference (§4.4).
pub struct DefaceJob {
    /// Keyed by the **original** FrameOfReferenceUID.
    pub coverage: BTreeMap<String, ForCoverage>,
}

pub enum ForCoverage {
    /// Positioned by the operator in this frame.
    Authored(DefaceSpec),
    /// Carried from an authored frame over a chain of rigid REGs.
    Registered { spec: DefaceSpec, from_for: String, via_regs: Vec<String> },
    /// The operator chose to write this frame's images unmasked (§4.4).
    WriteUnmasked,
}
```

Rule: a pixel (or contour point, or SEG voxel) is removed when its **centre**
lies on the removed side of the plane **or** inside the block — one predicate:

```rust
pub fn masks(spec: &DefaceSpec, p: [f64; 3]) -> bool
```

Coordinates are `f64` in patient mm. **Frame rule:** the viewer works in
MPR-local mm (patient − volume origin); the conversion to patient mm happens
exactly once, when a spec leaves the viewer (`MprViewer::deface_spec()`), and
the reverse once when a spec is loaded into it. Nothing downstream ever sees
MPR-local coordinates.

A rigid transform `M` (4×4, patient mm of frame A → frame B) carries a spec by
mapping `point` and `center` as points and `normal` and `axes` by the rotation
part; `half` is unchanged. Before use, `M` is checked to be rigid (rotation part
orthonormal within 1e-4, determinant +1); anything else makes the path unusable.

---

## 3. The pixel stage

### 3.1 Place in the pipeline

Between plan-33 §8 step 7 (custom rules) and step 8 (provenance stamp):

> **7a. Deface** — look up the object's original `FrameOfReferenceUID` in the
> job's `DefaceJob`. Images are masked (§3.2–3.5), RTSTRUCT and SEG are
> clipped (§4.3). The outcome (masked / clipped / skipped with a reason /
> failed) goes to the `DeidReport` and drives step 8.

The stage reads `FrameOfReferenceUID`, IPP and IOP **in the snapshot** (step 1),
because steps 3/4 remap the FoR UID; the `DefaceJob` is keyed by *original*
UIDs. Geometry attributes themselves are `K` in the profile.

`Deidentifier::new` takes an `Option<DefaceJob>`; `apply` stays the single
entry point, so the preview of plan-56 §5 shows the attribute changes too (it
does not show pixels).

### 3.2 Which objects are touched

| Object | Action |
|---|---|
| Single-frame image (CT, MR, PT, NM, …) with PixelData, IPP, IOP, PixelSpacing, FoR covered | **masked** |
| Same, FoR covered with `WriteUnmasked` | written unmasked, no claim |
| Image whose FoR is not covered | cannot happen at run time — the tab blocks the run until resolved (§4.4) |
| Image without plane geometry (secondary capture, screenshot, RT Image/DRR, video, encapsulated PDF) | **cannot be masked**: listed as an unresolved item before the run (§4.4) — leave out or write unmasked |
| `NumberOfFrames > 1` image with functional groups (enhanced CT/MR/PET) | **failed**: "enhanced multi-frame is not supported for defacing", nothing written |
| `SamplesPerPixel ≠ 1` image | treated like an image without plane geometry |
| RTSTRUCT | **clipped** in each ROI's frame of reference (§4.3) |
| SEG | **clipped** frame by frame (§4.3) |
| RTDOSE, RTPLAN, REG, KOS, SR, PR | untouched by this stage |

A failure fails the instance (it is not written), as any other engine error
does: writing it unmasked under a job that claims defacing would be the worst
outcome.

### 3.3 The mask

For pixel `(r, c)` of an instance with IPP `o`, row cosine `x` (column index
direction), column cosine `y`, spacing `(Δr, Δc)`:

```
p(r, c) = o + c·Δc·x + r·Δr·y
```

The plane distance `normal·(p − point)` is affine in `(r, c)`, so it is computed
incrementally per row; the box test is three affine dot products. Cost is a few
multiply-adds per pixel — negligible next to decode and IO. A row iterator next
to `masks` provides this; the preview (§5.3) uses the same code.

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
- Uncompressed sources go through the same path, so there is one code path.
- An instance whose frame of reference is covered but where no pixel is masked
  (a PET slice through the pelvis) is still written through this path and still
  carries the claim: it was checked and has nothing to remove.

### 3.5 Fill value

`FillPolicy::Air` resolves per instance:

| Modality | Fill |
|---|---|
| CT | `round((−1000 − intercept) / slope)` clamped to the stored range |
| any, with `PixelPaddingValue` | that value |
| otherwise (MR, PT, NM, …) | the smallest representable stored value (0 for unsigned) |

For PET the smallest stored value is 0 counts, i.e. no activity, which is what
"air" means there. `FillPolicy::Value(v)` maps `v` through the instance's
rescale the same way. One fill for both shapes is enough: the block sits inside
the face, so with a plane present it is usually already gone, and without one
air in the mouth is as unidentifying as tissue.

### 3.6 Provenance — only what is true

This extends plan-33 §8 step 8 and its honest-claim rule.

**On a masked image or a clipped SEG** (both carry the General Image module):

- `(0028,0302) RecognizableVisualFeatures = NO`.
- `113102` *Clean Recognizable Visual Features Option* (scheme `DCM`) added to
  `(0012,0064)` — **only when the Basic Profile is claimed at all**
  (`method_codes()` non-empty), the same reasoning plan-33 applies to every
  other option.
- `(0012,0063)` gets one more component: `Defaced: cut plane` /
  `Defaced: dental block` / `Defaced: cut plane and dental block`, plus
  `(geometry via spatial registration)` when the frame was `Registered`.

**On a clipped RTSTRUCT:** the `113102` code and the `(0012,0063)` component;
no `(0028,0302)` (the RT Structure Set IOD has no General Image module).

**On anything written unmasked** (a `WriteUnmasked` frame, an image without
plane geometry the operator chose to keep): none of the above, and
`RecognizableVisualFeatures` is left as it was.

**Not claimed:** `113101` *Clean Pixel Data* (that option is about burned-in
text).

**Not marked as derived** (decided): `ImageType` is left unchanged and no
`SourceImageSequence` or `DerivationDescription` is added. A
`SourceImageSequence` would put the original SOP UIDs straight back into the
object, and the provenance attributes above are where this information belongs.

`method_codes()` becomes per-instance-aware: the run report states the codes
claimed by defaced objects and those claimed by all others separately, so the
report and the data cannot drift.

---

## 4. Job-level rules

### 4.1 UIDs

Changing pixel data or contours requires a new SOP Instance UID. **Defacing is
not offered together with *Retain UIDs*** (plan-33 §4): the run button is
disabled with the reason, like the missing destination (plan-33 §9.3). Silently
forcing a new UID under *Retain UIDs* would break that option's meaning; keeping
the UID would give two different objects the same identity.

### 4.2 Header pass

The tab knows the scope's series but not every instance's frame of reference or
geometry until the files are retrieved. Once the scope fetch completes, a cheap
header pass (stop before PixelData, as `rt_bundle_worker::extract` does)
collects per instance: SOP class, `FrameOfReferenceUID`, presence of
IPP/IOP/PixelSpacing, `NumberOfFrames` and functional groups. For RTSTRUCT it
reads each ROI's `ReferencedFrameOfReferenceUID`; for REG objects in the scope
it parses the registration items (`for_graph::parse_registration_items`). This
pass feeds the coverage table of §4.4.

### 4.3 Clipping RTSTRUCT and SEG

Contours and masks are cut with the same `masks` predicate and the same
`DefaceSpec` as the images of their frame of reference. Clipping is always on
when defacing is on — there is no option to leave them unclipped, because an
External/BODY contour or a skin segment reconstructs the face in 3-D without
any image pixels.

**RTSTRUCT.** Each `StructureSetROISequence` item names its frame of reference
`(3006,0024)`; its contours in `ROIContourSequence` are clipped with that
frame's spec. An RTSTRUCT whose ROIs reference an uncovered frame is an
unresolved item in §4.4, like an image.

| Contour type | Clipping |
|---|---|
| `CLOSED_PLANAR` | Project into the contour's own plane (Newell normal). The removed region there is the half-plane cut by the plane (all or nothing when parallel) united with the box cross-section (a convex polygon of up to six vertices). Result = contour − region, with a polygon-boolean crate (§8). 0..n result polygons; each becomes its own contour item. |
| `POINT` | removed when `masks` is true |
| `OPEN_PLANAR`, `OPEN_NONPLANAR` | each segment clipped exactly against the plane and the box faces; the surviving runs become separate items |

- **Holes and the XOR convention.** The browser reads contours on one plane
  with XOR semantics (plan-48), as most TPS do. Set difference distributes over
  symmetric difference — `(A ⊕ B) − R = (A − R) ⊕ (B − R)` — so clipping each
  contour on its own is exact for an ROI whose holes are encoded as nested
  contours. When the dental block lies wholly inside a contour (inside the
  External, typically), the difference has a hole; it is written as an extra
  contour on the same plane, which is what the XOR convention means.
- **Bookkeeping.** A split item keeps `ContourImageSequence` and the other item
  attributes; additional pieces get `ContourNumber` values above the ROI's
  current maximum; `AttachedContours (3006,0049)` is removed from any clipped
  item (the geometry it referred to changed). `ROIVolume (3006,002C)` is removed
  from any ROI that was clipped — it is stale.
- **An ROI left with no contours keeps its definition.** The
  `StructureSetROISequence` and `RTROIObservationsSequence` entries stay (plans
  and dose objects reference ROI numbers); the `ROIContourSequence` item stays
  without a `ContourSequence` (Type 3).
- A contour that lies entirely in the kept region is untouched byte for byte.

**SEG.** Frames carry their own geometry in the shared and per-frame functional
groups (Plane Position, Plane Orientation, Pixel Measures), which `seg_worker`
already parses; those accessors move to a shared helper so the clipper and the
viewer read SEG geometry the same way.

- `BINARY` (1 bit, packed continuously across frames — frames need not start on
  a byte boundary): masked bits cleared by absolute bit index.
- `FRACTIONAL` (8 bit): masked samples set to 0.
- `LABELMAP` (newer SEG, 8/16 bit): masked samples set to 0, the background label.
- Encapsulated SEG is decoded and written native, as images are (§3.4).
- Frames left empty are **kept**: removing them would mean renumbering the
  per-frame functional groups and dimension index values for no privacy gain.

RTDOSE `DVHSequence` entries stay as they are: they are numeric and do not show
the face, and recomputing them from clipped structures would invent data.

### 4.4 Several image series and frames of reference

A study commonly holds a CT, a PET acquired with it, and an MR from another
session, plus localizers and perhaps screenshots. The rule is simple: **every
object in the job that can show the face must be defaced, left out, or
explicitly written unmasked, before the run starts.** The unit of coverage is
the frame of reference, because one plane and one block in patient space serve
every image in it.

**How each frame gets its geometry**, in order of precedence:

1. **Authored** — the operator positioned plane and block in a viewer showing a
   series of that frame (§5, §6).
2. **Registered** — the frame is connected to an authored frame by a chain of
   **rigid** REG objects in the scope. `ForGraph::from_regs` +
   `transform_between` (`app/for_graph.rs`, already restricted to `RIGID`
   matrices) give the 4×4; the spec is carried as §2.2 describes. A frame
   reachable from several authored frames uses the shortest path from the
   first one in the coverage table; the row says which.
3. **Not covered** — needs a decision (below).

**Typical cases:**

| Situation | Outcome |
|---|---|
| PET/CT: PET and CT share a frame of reference | the CT's spec covers the PET, the CT localizer and the attenuation map automatically |
| MR in its own frame, rigid REG CT↔MR in the study | MR covered *Registered*; the operator previews it (registration error moves the plane by the same few mm) |
| MR in its own frame, no REG (or only a deformable one) | not covered → *Define in viewer* positions a separate spec on the MR |
| Several MR sequences of one session | usually one frame → one spec covers all of them |
| Screenshot, DRR, RT Image without plane geometry | cannot be masked → leave out or write unmasked |

**The coverage table** in the anonymize tab, built from the header pass (§4.2):

```
 Defacing   Fill: air                                                          [Remove defacing]
 Frame of reference   Objects                                  Coverage
 …3.7                 CT Head (412), CT Topogram (1),          ✔ defined           [Show in viewer]
                      PET AC (89), PET NAC (89), RTSTRUCT
 …9.1                 MR T1 (176), MR FLAIR (40)               ✔ via REG …5.2      [Preview] [Define here instead]
 …4.4                 MR DWI (30)                              ✖ not covered       [Define in viewer] [Leave out] [Write unmasked]
 (no geometry)        SC Screenshot (1)                        ✖ cannot be masked  [Leave out] [Write unmasked]
 ✖ enhanced multi-frame: MR Enhanced (1 instance) will fail — leave it out to run cleanly        [Leave out]
```

- The run button is **disabled while any row is ✖**, with "n objects that may
  show the face are not covered".
- *Leave out* deselects those series in the scope tree. With the *Replace the
  originals* destination pruning is not allowed (plan-33 §9.3), so only
  *Define* or *Write unmasked* remain there.
- *Write unmasked* is an explicit per-row choice, shown in a warning colour,
  repeated in the confirmation dialog and listed in the run report. Those
  objects carry no defacing claim (§3.6).
- *Preview* on a *Registered* row opens a viewer on a series of that frame with
  the carried spec loaded and preview on (§5.3) — the operator's check of the
  registration. Adjusting it there turns the row into *Authored* (option 1
  overrides 2).
- *Define here instead* does the same without waiting for a doubt.
- Only REG objects **in the scope** are used. A REG elsewhere in the archive is
  not fetched behind the operator's back; the row says "no rigid registration in
  the scope", and widening the scope to the patient or defining the frame
  directly are the two ways forward. A REG in the scope is anonymized with
  everything else, so its references stay consistent (plan-33 §4).

### 4.5 Job modes and destinations

- Only in `JobMode::Deidentify`. In `JobMode::Modify` (plan-56) nothing is
  claimed by design, and a pixel edit with no provenance is not something the
  bulk-modify tool should do quietly.
- All destinations are allowed. For **Replace the originals** the confirmation
  adds: "Pixel data and contours will be overwritten; the originals go to the
  recycle bin." The existing full-scope / recycle-bin / re-index rules are
  unchanged.
- The specs are **not** stored in a saved de-ident profile — they belong to one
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
    /// The anonymize tab this viewer authors for, when opened from one (§6).
    pub target: Option<TabId>,
    drag: Option<DefaceDrag>,      // which handle is held
}
```

Enabled for a primary volume with an IOP (CT, MR, PET and any other volumetric
modality). The viewer needs the primary series' `FrameOfReferenceUID`, which it
does not carry today: the series worker reads it from the first instance's
header and passes it with the volume, stored next to the volume origin.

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
sidebar (a new compact renderer in `info_pane/`) has *Add plane* / *Add block* /
*Remove*, fill policy, *Preview*, numeric read-outs (point, normal angles, box
size in mm) for fine adjustment, and the hand-off button of §6.

When structures are loaded, preview also clips their display (§5.3), so the
operator sees the External contour lose its face along with the image.

egui rule from CLAUDE.md: handle hits are collected during drawing and the
tool state is mutated after the closures return.

### 5.3 Preview

*Preview* applies `masks` to a **copy** of the displayed volume — voxel centres
in patient mm, filled with the air value in the volume's units — and points the
2-D views and the 3-D surface extraction at the copy. The CT iso-surface and the
MR body envelope (plan-38) rebuild from it, so the operator sees the face (or
its absence) directly. Structure meshes and contour overlays are drawn through
the same clip (display only — the `structures` vector and every side-array keyed
by its index are untouched, per the structure-index invariant). Turning preview
off drops the copy.

The copy is rebuilt on drag release, not per frame; for a 512×512×300 CT that
is a sub-second pass on a worker thread (`TaskResult` back, as every slow path).
The original volume is never modified.

### 5.4 Default placement

*Add plane* places it on the sagittal view perpendicular to the A-P axis, at
the anterior end of the body envelope minus 40 mm (CT: the −500 HU iso-surface
bounding box; MR/PET: the plan-38 envelope or an Otsu foreground), normal
pointing anterior. *Add block* centres a 70 × 40 × 35 mm box (L-R × A-P × S-I)
at 75 % of the way from the head's superior end to the chin along S-I, 20 mm
behind the anterior skin. These are a start, never a claim; the operator moves
them. When the viewer is opened for a *Registered* or *Define here instead* row,
it starts from the carried spec instead.

---

## 6. Viewer ↔ anonymize tab

The **anonymize tab is the hub**: it owns the `DefaceJob` (one entry per frame
of reference) and the coverage table. Viewers author specs for it.

**Starting from the viewer** — *Anonymize study with defacing…* (sidebar,
enabled when at least one shape exists):

1. Builds the `DefaceSpec` in patient mm (§2.2) with the primary series'
   original FoR UID.
2. Opens the Anonymize tab for the **study** of the primary series through the
   existing `handle_anonymize` path (`prepare_scope_fetch`), so the scope tree,
   destinations and profiles are exactly those of a tree-opened tab.
3. Seeds its `DefaceJob` with that spec as *Authored*, and sets the viewer's
   `target` to the new tab's `TabId`.

**Starting from the anonymize tab** — a tree-opened tab shows *Add defacing…*,
which builds the coverage table with every row ✖; the rows' buttons then work
as below.

**Row buttons** (§4.4):

- *Define in viewer* / *Define here instead* / *Preview* open an MPR viewer on
  a representative series of that frame (the volumetric series with the most
  instances) through the normal series-open path of the browser tab the
  anonymize tab came from, with `target` set to the anonymize tab's `TabId` and
  the carried spec, if any, loaded.
- In a viewer with a `target`, the sidebar button reads *Use for anonymization*
  and sends the spec to the target through a deferred app action resolved with
  `tab_mut(target)`; `None` (anonymize tab closed) disables the button with
  "anonymize tab closed".
- *Show in viewer* activates the viewer by its `TabId`; disabled when the viewer
  was closed.

The anonymize tab **copies** each spec when it is sent; it never reads a viewer
live. The specs in the request are the ones the operator confirmed. Sending a
second spec for a frame replaces the first (with a one-line notice in the row).

`AnonymizeRequest` gets `deface: Option<DefaceJob>`; `build_engine` passes it to
`Deidentifier::new`.

---

## 7. Report

`DeidReport` gains `deface: DefaceOutcome` (`NotApplicable | Masked { pixels } |
Clipped { contours_cut, contours_removed, voxels } | WrittenUnmasked(reason) |
Failed(reason)`). `RunReport` aggregates it into a *Defacing* section of the
Markdown report:

- per frame of reference: coverage kind (*Authored* / *Registered* via which
  REGs / *Write unmasked*) and the geometry (point/normal, box
  centre/axes/size, fill) in that frame's patient mm — not PHI, and documents
  what was done;
- counts per object kind: images masked, RTSTRUCT contours cut / removed, SEG
  frames touched, objects written unmasked (grouped by reason), failures;
- the codes claimed by defaced objects vs. the rest (§3.6).

As in plan-33, no attribute values and no UID mapping; failed instances are
named by original SOP UID. Frame-of-reference UIDs are reported **shortened to
their last two components**, enough to tell the rows apart without making the
report a linkage table.

---

## 8. Where the code lives

| File | Layer | Contents |
|---|---|---|
| `src/model/deface.rs` | model | `DefaceSpec`, `CutPlane`, `DentalBlock`, `FillPolicy`, `DefaceJob`, `masks()`, row iterator, rigid carry + check, MPR-local ↔ patient helpers |
| `src/dicomhelper/deident/deface.rs` | dicomhelper | image classification (§3.2), decode, mask, write native, fill resolution, stamp additions |
| `src/dicomhelper/deident/deface_rt.rs` | dicomhelper | RTSTRUCT contour clipping, SEG frame clipping (§4.3) |
| `src/dicomhelper/seg_geometry.rs` | dicomhelper | SEG functional-group geometry accessors, moved out of `app/seg_worker.rs` and shared |
| `src/dicomhelper/deident/mod.rs` | dicomhelper | step 7a, snapshot of FoR/IPP/IOP, `method_codes` per object |
| `src/dicomhelper/deident/report.rs` | dicomhelper | `DefaceOutcome`, report section |
| `src/app/for_graph.rs` | app | visibility widened for the anonymize worker; no logic change |
| `src/app/anonymize_worker.rs` | app | pass the job; header pass and coverage (§4.2, §4.4) |
| `src/ui/anonymize_tab.rs` | ui | Defacing section, coverage table, Retain-UIDs lock, confirmation text |
| `src/ui/mpr_viewer/deface.rs` | ui | `DefaceTool`, hit-testing, drag handling, `target` |
| `src/ui/mpr_viewer/viewport_render/{cells,input}.rs` | ui | overlays and handles; clipped structure display in preview |
| `src/ui/mpr_viewer/three_d/` | ui | quad + wireframe overlay; surface from the preview copy |
| `src/ui/mpr_viewer/info_pane/` | ui | sidebar renderer |
| `src/app/series_worker.rs` | app | carry the primary series' FoR UID to the viewer |

**New dependency:** a polygon-boolean crate for `CLOSED_PLANAR` difference —
`i_overlay` (the engine behind `geo`'s `BooleanOps`) directly, to avoid pulling
in all of `geo`. Chosen in phase 1 with an exact version, per the usual rule.
Hand-rolling Sutherland–Hodgman is **not** an option: it is correct only for
convex subjects and leaves zero-width bridges where a concave contour is cut
into several pieces.

`tools/check-layering.sh` holds: no `open_file` in `ui/`, `model/` stays
DICOM-free (the geometry types are plain numbers).

---

## 9. Phasing

| Phase | Deliverable | Reviewable on its own |
|---|---|---|
| 1 | `model/deface.rs`, `deident/deface.rs`, step 7a, stamp, report, image tests of §10 | yes — headless |
| 2 | `deident/deface_rt.rs` (RTSTRUCT + SEG clipping), `seg_geometry.rs` move, polygon dependency, clipping tests | yes — headless |
| 3 | Worker/tab wiring: `AnonymizeRequest.deface`, header pass, `ForGraph` coverage, coverage table with *Leave out* / *Write unmasked*, Retain-UIDs lock. A spec can be loaded from a JSON file behind a debug flag, so this phase is testable before the viewer tool exists | yes |
| 4 | Viewer tool: state, 2-D overlays and handles, 3-D overlay, preview (incl. clipped structures), default placement, both hand-off directions, FoR plumbing | first full GUI flow |
| 5 | *Optional:* specs in workspaces; enhanced multi-frame images | |

Phases 1–3 carry the data-safety risk and are tested without the GUI.

---

## 10. Tests

Machine-independent, synthetic in-memory objects, no fixture paths (CLAUDE.md).

**Images**

| # | Test | Asserts |
|---|---|---|
| 1 | `plane_side` | pixel centres on the normal side are masked, the others untouched; a pixel exactly on the plane is kept |
| 2 | `box_inside` | an oriented (rotated) box masks exactly the centres inside it |
| 3 | `tilted_localizer` | sagittal and coronal single-frame images in the same FoR are masked consistently with an axial one (same patient point ⇒ same decision) |
| 4 | `signed_unsigned_fill` | CT with intercept −1024 / unsigned and intercept 0 / signed both fill with stored −1000 HU; a value outside the range clamps |
| 5 | `pet_fill` | a PT image fills with 0 |
| 6 | `bits_stored` | 12-of-16 data: masked samples within 12 bits, bits above HighBit cleared in masked pixels only |
| 7 | `padding_value` | MR with PixelPaddingValue fills with it |
| 8 | `compressed_to_native` | an encapsulated source is written native, transfer syntax updated in meta, pixels as expected. Needs an encoder usable in-test (RLE Lossless is simple enough to hand-encode a tiny frame); if impractical, this falls back to manual checklist item 9 with a compressed source |
| 9 | `lossy_flag_kept` | `LossyImageCompression = 01` survives |
| 10 | `enhanced_fails` | multi-frame image with functional groups ⇒ instance fails, nothing written |
| 11 | `write_unmasked_no_claim` | `WriteUnmasked` frame ⇒ pixels byte-identical, no `113102`, `RecognizableVisualFeatures` unchanged |
| 12 | `stamp_masked` | masked image: `RecognizableVisualFeatures = NO`, `113102` present, `(0012,0063)` names the shapes; `ImageType` unchanged, no `SourceImageSequence` |
| 13 | `no_claim_without_profile` | settings that void the Basic Profile ⇒ pixels masked, but no `(0012,0064)` and no `113102` |
| 14 | `retain_uids_rejected` | `Deidentifier::new` with Retain UIDs and a job returns an error |
| 15 | `for_snapshot_before_remap` | the job matches the **original** FoR UID although step 4 remaps it |

**Frames of reference**

| # | Test | Asserts |
|---|---|---|
| 16 | `frame_conversion_roundtrip` | MPR-local → patient → MPR-local is identity; patient spec ≠ local spec when the origin is non-zero |
| 17 | `rigid_carry` | a spec carried by a rigid matrix masks the same physical points in frame B as the original in frame A (synthetic CT and MR of one phantom point set) |
| 18 | `non_rigid_rejected` | a matrix with scale or shear is refused as a carry path |
| 19 | `coverage_classification` | shared FoR ⇒ covered; rigid REG in scope ⇒ *Registered*; no REG ⇒ uncovered; screenshot ⇒ cannot be masked; authored overrides registered |

**RTSTRUCT and SEG**

| # | Test | Asserts |
|---|---|---|
| 20 | `contour_half_plane` | a square contour crossing the plane is cut to the kept part; vertex count and `NumberOfContourPoints` match |
| 21 | `concave_split` | a U-shaped contour cut across both arms yields two contour items, not one bridged polygon |
| 22 | `block_hole_xor` | a box wholly inside a contour yields the outer contour plus a hole contour on the same plane; the XOR area equals outer − box |
| 23 | `xor_distributes` | an ROI with a nested hole contour, clipped per contour, has the same XOR area as clipping the composed region |
| 24 | `roi_kept_when_empty` | an ROI fully removed keeps its StructureSetROI and Observations entries, loses its `ContourSequence`; `ROIVolume` removed on clipped ROIs |
| 25 | `points_and_open` | POINT inside the region removed; an OPEN_PLANAR polyline crossing the plane twice yields two runs |
| 26 | `untouched_contour_identical` | a contour wholly in the kept region is byte-identical |
| 27 | `seg_binary_unaligned` | BINARY SEG whose frames do not start on byte boundaries: exactly the masked bits cleared across frame borders |
| 28 | `seg_fractional_labelmap` | FRACTIONAL and LABELMAP samples zeroed; empty frames kept, frame count unchanged |
| 29 | `rtstruct_uncovered_for` | an ROI in an uncovered frame is reported as unresolved by the coverage pass |

**Shared**

| # | Test | Asserts |
|---|---|---|
| 30 | `report_section` | report lists coverage, counts and geometry, shortened FoR UIDs, no attribute values |
| 31 | `preview_matches_writer` | volume preview and per-instance masking agree on every voxel of a small synthetic stack |

---

## 11. Settled decisions

| Decision | Where |
|---|---|
| Geometry is authored in the viewer but applied per instance in patient space, never written from `ImageVolume` | §2.1 |
| One predicate — "centre on the removed side or inside the box" — for images, contours, SEG voxels and the preview | §2.2, §3.3, §4.3, §5.3 |
| Coverage is per frame of reference; every object that can show the face is defaced, left out, or explicitly written unmasked before the run | §4.4 |
| Geometry crosses frames only over **rigid** REGs **in the scope**; deformable REGs are not used; an operator-authored spec overrides a carried one | §4.4 |
| **RTSTRUCT and SEG are always clipped** with the same geometry — no unclipped option (user decision) | §4.3 |
| Contours are clipped per item with a real polygon boolean; holes use the XOR convention; ROIs left empty keep their definitions | §4.3 |
| Empty SEG frames are kept | §4.3 |
| Unsupported images either fail (enhanced multi-frame: not written) or must be resolved explicitly — never written as if masked | §3.2, §4.4 |
| Output is uncompressed Explicit VR LE; lossy flags kept | §3.4 |
| Claim `113102` / `RecognizableVisualFeatures = NO` only on defaced objects and only with the Basic Profile; never `113101` | §3.6 |
| **Not marked as derived**: `ImageType` unchanged, no `SourceImageSequence` or `DerivationDescription` (user decision) | §3.6 |
| Defacing excludes *Retain UIDs* | §4.1 |
| Only in `JobMode::Deidentify`; specs not part of saved profiles | §4.5 |
| The anonymize tab is the hub, copies specs when sent, and addresses viewers by `TabId` | §6 |
| RTDOSE (incl. its DVH sequence) is not modified | §1.2, §4.3 |

---

## 12. Manual GUI checklist

1. Open a head CT in the MPR viewer → enable the defacing tool → *Add plane*:
   it appears anterior to the face in the sagittal view, its intersection in the
   axial view, the quad in 3-D.
2. Drag the plane line and tilt handle in sagittal and axial: all views and the
   3-D quad follow; the hatched side is the face side.
3. *Add block*: box rectangles appear in all three views around the teeth;
   resize by edges, move by dragging inside, tilt in sagittal; the wireframe
   follows in 3-D.
4. *Preview* on: 2-D views show the removed region as air, the 3-D skin surface
   has no face; with an RTSTRUCT loaded, the External contour and mesh are cut
   too. Off: original back; ROI table, DVH and visibility unaffected throughout.
5. Repeat 1–4 on a head MR and a PET: the preview surface is the plan-38
   envelope / foreground.
6. *Anonymize study with defacing…* on a PET/CT study with an MR: the tab opens
   with the coverage table — CT frame *defined*, PET listed under it, MR row
   *via REG* if a rigid REG is in the study, otherwise ✖.
7. With an ✖ row the run button is disabled and says why. *Leave out*
   deselects that series; *Write unmasked* turns the row orange and enables the
   run; the confirmation dialog lists it.
8. *Define in viewer* on the MR row: a viewer opens on the MR; position the
   shapes; *Use for anonymization*: the row turns *defined*. *Preview* on a
   *via REG* row shows the carried plane on the MR.
9. Run to a folder; open the output: CT, topogram and PET show the cut and the
   block in every orientation; the MR too; `(0028,0302) = NO`, `(0012,0064)`
   contains `113102`, `(0012,0063)` names the shapes; `ImageType` unchanged;
   transfer syntax is Explicit VR LE.
10. Open the output RTSTRUCT on the output CT: the External ends at the plane,
    has a hole where the block was, and the other ROIs are cut where they
    crossed; an ROI that lay wholly in front of the plane is still listed, with
    no contours. A SEG skin segment is cut the same way.
11. The *Write unmasked* series in the output is unchanged and carries no
    `113102`.
12. Select *Retain UIDs*: the run button is disabled and says why.
13. Close the anonymize tab while a viewer targets it: the viewer's *Use for
    anonymization* disables. Close the viewer: *Show in viewer* disables.
14. *Replace the originals* on a folder source: only *Define* / *Write
    unmasked* are offered for ✖ rows; the confirmation mentions pixel data,
    contours and the recycle bin; afterwards the tree shows the defaced objects.
15. Save run report: the *Defacing* section lists each frame's coverage and
    geometry, the counts (images, contours cut/removed, SEG frames), the codes,
    shortened FoR UIDs, and no attribute values.

---

## 13. Documentation to update

- `doc/tools.md` — Anonymizer section: *Defacing*, positioning, the coverage
  table, what is and is not covered (ears, deformable REG, enhanced
  multi-frame, images without plane geometry), RTSTRUCT/SEG clipping.
- `doc/dcs/01_overview.md` §1.6 and `doc/dcs/08_security.md` §8.4.4 — add
  *Clean Recognizable Visual Features Option* (operator-positioned; image IODs
  with plane geometry, RTSTRUCT, SEG) to the supported options.
- plan-33 §1.2 — point to this plan for the retired part of the non-goal.
- `CHANGELOG.md`.

---

## 14. Implementation notes

Where the code deliberately differs from the text above:

- **Signed fill values are sign-extended** (§3.4). Clearing every bit above
  `HighBit` is right for unsigned data (it also clears a legacy overlay) but
  wrong for a negative fill in signed data with `BitsStored < BitsAllocated`:
  readers that take a 16-bit word as `i16` — this browser's own
  `frame_decode` among them — would read −1000 HU stored in 12 bits as +3096.
  `SampleFormat::encode` clears the high bits for unsigned data and
  sign-extends for signed data.
- **Non-CT air** without PixelPaddingValue is the stored value of modality 0
  (no signal), not the smallest representable value (§3.5). The two agree for
  unsigned data without an intercept; for signed PET the smallest stored value
  would be strongly negative activity.
- **Viewer frame.** The MPR viewer draws in mm along the volume's own axes
  (`voxel × spacing`), which is "patient − origin" only for an identity IOP.
  The conversion is `model::deface::VolumeFrame` (origin + IOP axes), so
  feet-first and sagittally acquired volumes convert correctly; it still
  happens exactly once each way (`MprViewer::deface_spec`, `sync_deface`).
- `Deidentifier::with_deface(job)` is a builder step after `new`, not a new
  argument; it refuses Retain UIDs and Modify mode.
- `DefaceJob` has `unmasked_series`: the engine fails an unmaskable image
  unless the operator released its series, so "write unmasked" is never a
  default.
- `DefaceOutcome` splits SEG from RTSTRUCT (`SegClipped { frames, voxels }`
  next to `Clipped { contours_cut, contours_removed }`).
- The `(0012,0063)` suffix is "(via spatial registration)": LO components are
  limited to 64 characters.
- A lossy source that lacks `LossyImageCompression` gets `01` (§3.4 only says
  an existing flag is kept).
- A **Parametric Map with Modality `RT`** (how Brainlab stores dose
  distributions) is treated like RTDOSE: not modified, so it stays aligned with
  the images (its geometry is untouched; its FoR UID is remapped consistently).
  Parametric maps of other modalities (ADC, perfusion) derive from anatomy and
  are refused like other enhanced multi-frame images.
- An RTSTRUCT whose ROI contours name an ROI the structure set does not define
  fails rather than passing those contours through.
- The fill policy is chosen in the anonymize tab and applies to every frame;
  the viewer sidebar has no fill control.
- Images without plane geometry get one coverage row per series, so *Leave
  out* / *Write unmasked* act on exactly one series.
- The block's rotation knob turns it about the axis through the current view
  in every view, not only the sagittal one.
- The preview's structure clip is display-only and approximate: 2-D contour
  segments are dropped by midpoint, 3-D mesh triangles by centroid.
- Test 8 uses a hand-encoded RLE Lossless frame; test 9 checks that an
  existing flag survives, not the flag being added (that needs a lossy codec in
  the test).
