# Plan 38 — MR surface extraction in the 3D pane

Status: **proposed** (2026-09-03). Body envelope for MR, an experimental skull
estimate, and an MR acquisition probe to support both.

## Goal

Open an MR series in the 3D pane and see **one clean, closed body envelope** —
the same quality of picture CT already gives — instead of the current tangle of
nested surfaces. Optionally, and clearly labelled as an estimate, a calvarial
bone surface for head MR.

---

## Root cause

For non-CT volumes the code sets `bone = None`
([iso.rs:153](../ui/mpr_viewer/three_d/iso.rs#L153)) — **no bone mesh is ever
built for MR today.** The reported symptom "bony renderings are arbitrary and not
related to the bones" is therefore not a bone mesh at all: it is the *skin* mesh.

The Otsu arm runs marching tetrahedra directly on the blurred intensity volume
([iso.rs:147-148](../ui/mpr_viewer/three_d/iso.rs#L147-L148)), so **every**
dark↔bright transition inside the head emits its own closed surface — sinuses,
ventricles, cortical-bone voids, the marrow/tissue boundary. Those nested shells
sit behind the translucent skin material
([gpu.rs:477-482](../ui/mpr_viewer/three_d/gpu.rs#L477-L482)) and read as
bone-shaped clutter. The same nesting is what makes the envelope look
hole-riddled.

So the threshold is **not** the problem. `otsu_threshold`
([iso.rs:243-310](../ui/mpr_viewer/three_d/iso.rs#L243-L310)) is a correct
256-bin between-class-variance split and stays as it is. What is missing is
everything that should happen *after* it:

```text
today:  intensity ──blur──> marching tets          → nested shells
plan:   intensity ──Otsu──> mask ──clean──> SDF ──> marching tets → one solid
```

---

## Decisions

### 1. Clean the mask, don't add edge detection

*Rejected:* Canny / gradient edge detection per slice, feeding contour
coordinates to the surface generator. That is the RTSTRUCT contour path
([sdf_contour.rs](../ui/mpr_viewer/structure_mesh/sdf_contour.rs)) and it
reintroduces slice-to-slice correspondence problems marching tetrahedra does not
have. The mesher is already written, already IOP-correct and already pinned by
tests ([iso.rs:312-457](../ui/mpr_viewer/three_d/iso.rs#L312-L457), plan-13).
Keep it and hand it a cleaned mask.

### 2. Smooth with a distance field, not a box blur

The existing pre-blur ([iso.rs:118](../ui/mpr_viewer/three_d/iso.rs#L118)) is a
3×3×3 mean in **index** space. On a 1×1×4 mm MR stack that smooths four times
further in mm along Z than in plane, which is a direct cause of the stairstep
look.

[`euclidean_distance_transform`](../ui/mpr_viewer/structure_mesh/sdf_mask.rs#L117)
already in the tree is an exact anisotropic Euclidean DT (Felzenszwalb &
Huttenlocher) taking `(dz, dy, dx)` in millimetres. Building an SDF from the mask
and meshing its zero level is mm-correct by construction — and it hands us
dilation, erosion, opening and closing for free, just by thresholding the
distance. **No morphology exists anywhere in the repo today**, so this is the
substrate the whole plan is built on.

### 3. The skull is a voxel test, not a ray march

*Rejected:* marching inward along skin-surface normals looking for
drop → rise → drop. It produces a point cloud carrying the **skin's** topology,
which cannot represent orbits, the foramen magnum or the mastoids, and gives the
mesher nothing closed to work with.

The same physical insight — bone is a dark layer sandwiched between bright scalp
and bright brain/CSF — expressed **per voxel** keeps full topological freedom and
reuses the entire pipeline. See "Skull extraction" below.

### 4. The acquisition probe informs parameters; it never switches algorithms

*Rejected:* branching the extraction on T1-vs-T2. The sandwich test is
weighting-agnostic by construction: it asks "bright–dark–bright along the inward
normal?", and does not care whether the bright inner side is CSF (T2) or brain
(T1).

Weighting still matters, because it changes what sits *next to* the bone:

| Sequence | outer neighbour (scalp fat) | inner neighbour (CSF) |
| --- | --- | --- |
| T1 | bright ✓ | **dark** — merges with skull into one dark band |
| T2 | bright ✓ | bright ✓ — bounds the inner table sharply |
| STIR / fat-sat | **dark** — outer table merges with scalp | varies |

So the probe gets three narrow jobs (gate by region, relax one sandwich side when
fat-suppressed, set one depth constant) and nothing more.

### 5. Spine extraction is out of scope

*Rejected for now:* marrow-seeded region growing for vertebrae. It needs a seed
point, making it an interactive-segmentation feature rather than automatic
rendering; and bright marrow is not separable by intensity alone from fat, discs
and CSF in an arbitrary sequence. Worth revisiting as an explicit "click a
vertebra to grow a region" tool.

---

## Strategy routing

`IsoStrategy` ([iso.rs:24-37](../ui/mpr_viewer/three_d/iso.rs#L24-L37)) goes from
two arms to three:

| Modality | Strategy | Behaviour |
| --- | --- | --- |
| `CT` | `Ct` | **Unchanged.** Fixed −300 / +250 HU, both meshes. |
| `MR` | `MrAnatomy` | New mask pipeline; optional experimental skull. |
| everything else (`RTDOSE`, `PT`, `None`, …) | `Otsu` | **Unchanged** raw-intensity envelope. |

RTDOSE self-labels to reach the Otsu arm
([dose_worker.rs:699-701](../app/dose_worker.rs#L699-L701)) and deliberately
keeps that path: a dose cloud is not anatomy, and "largest connected component"
and "interior cavity" do not mean the same thing there. The chosen strategy is
already logged at [iso.rs:111](../ui/mpr_viewer/three_d/iso.rs#L111).

---

## Body envelope (`MrAnatomy`)

Operating on the flat, downsampled buffer
[iso.rs:94-106](../ui/mpr_viewer/three_d/iso.rs#L94-L106) already builds
(`data[k*sx*sy + j*sx + i]`, dims `[sx, sy, sz]`):

1. **Otsu on the *unblurred* buffer.** Move the call ahead of the blur — blurring
   first smears the air/tissue edge outward and thickens the body. Log the
   foreground fraction and warn if it exceeds 60 % or falls below 1 %, which means
   the histogram split landed wrong.

2. **Binarize** to `Vec<bool>`.

3. **Connected components**, 3-D 6-connected, iterative BFS (**not** recursive —
   this runs on up to `MAX_ISO_VOXELS` = 6M voxels). Keep every component
   **≥ 5 % of the largest**.

   *Why not strictly the largest:* MR gap slices are filled with `0.0`
   ([image_volume.rs:320-325](../model/image_volume.rs#L320-L325)) — background.
   A single missing instance therefore **severs the body into two components**,
   and a largest-only rule would silently delete half the patient. The 5 % floor
   keeps both halves while still dropping noise speckle and ghosting, which are
   orders of magnitude smaller. Log the component histogram, and log loudly when
   [`slice_source`](../model/image_volume.rs#L40) reports gaps.

4. **Fill interior cavities.** Flood-fill *background*, 6-connected, from the
   volume border; anything unreached is an interior cavity and becomes
   foreground. This is what removes the sinuses, oral cavity and ventricles from
   the envelope.

   **Critical detail:** treat out-of-bounds as background and seed from every
   border voxel — behave as though the grid were padded by one voxel of air.
   Without that, a patient touching the FOV edge (the neck leaving the bottom
   slice, shoulders clipped laterally — the normal case, not the exception) lets
   the flood leak inside and nothing gets filled.

5. **Mask → SDF** via `euclidean_distance_transform` twice (`d_out - d_in`,
   exactly as [sdf_mask.rs:86-93](../ui/mpr_viewer/structure_mesh/sdf_mask.rs#L86-L93)),
   then `blur_passes` iterations of `box_blur_3d` on the **SDF**, so
   *Settings → Surface smoothing* keeps a meaningful effect on this path.

6. **Mesh** with the existing `extract_iso_mesh` at threshold `0.0`.

### Two hazards to pin with tests

**Polarity.** `extract_iso_mesh` treats *above threshold* as inside — it
sign-flips at [iso.rs:403](../ui/mpr_viewer/three_d/iso.rs#L403) — whereas an SDF
is **negative** inside. Pass `-sdf`. Getting this backwards produces an
inside-out mesh that still renders happily, which is exactly the coordinate-frame
bug class `CLAUDE.md` warns about.

**Index order.** `euclidean_distance_transform` takes `dims: (nz, ny, nx)` and
`spacing: (dz, dy, dx)`; `iso.rs` works in `[sx, sy, sz]`. The flat memory layout
is identical, so this is purely an argument-ordering hazard — pass `(sz, sy, sx)`
and `(dz*step, dy*step, dx*step)`.

---

## Skull extraction (experimental, default off)

A voxel is skull when **all five** hold:

| # | Criterion | How |
| --- | --- | --- |
| 1 | **Dark** | Below the Otsu threshold — cortical bone is a signal void |
| 2 | **Inside the body** | Inside the filled mask from step 4 — removes all background air, the ambiguity that makes naive dark-voxel selection impossible |
| 3 | **Shallow** | `depth ∈ [2 mm, band_max]`, `depth = -sdf`, reusing the SDF from step 5 — free |
| 4 | **Thin** | Not part of a blob (see below) |
| 5 | **Sandwiched** | Bright–dark–bright along the inward normal (see below) |

**Criterion 4 — thin, via morphological opening.** Open the dark-inside mask at
4 mm: erode = `edt_to_bright > 4 mm`, dilate = `edt_to_eroded ≤ 4 mm`. Opening
*keeps* fat structures and discards thin ones, so subtracting it isolates the
shell:

```text
shell = dark_inside AND NOT opening(dark_inside, 4 mm)
```

This is what separates the two skull tables from the frontal sinus, the mastoid
air cells and the ear canals. All of them are dark and all sit in the depth band
— but they are blobs, and the tables are shells.

**Criterion 5 — the sandwich, as a voxel test.** The body SDF's gradient gives an
inward normal at every voxel for free (central differences, no extra pass). For
each candidate, trilinearly sample intensity at `p ± 3 mm` along that normal and
require bright–dark–bright. Over the sinuses and skull base one side is air, so
the test fails and the surface *stops* there rather than inventing bone — a
principled reason for the mesh to end at the calvarium instead of degenerating
over the face.

Then: largest connected component → close at 1.5 mm to bridge pinholes → SDF →
`extract_iso_mesh`. Rendered with the existing bone material
([gpu.rs:489-494](../ui/mpr_viewer/three_d/gpu.rs#L489-L494)) — **no renderer
changes at all**.

Every constant lives in one `const` block at the top of the module so tuning
against real data is a one-line edit.

### Where this holds up, and where it will not

This must be stated in the settings tooltip, not only here.

- Reasonable on isotropic or near-isotropic head MR (1–1.5 mm); the calvarium is
  a clean connected shell at that resolution.
- **Degrades badly at 4–5 mm slice spacing**, which is much of clinical MR: the
  shell becomes one voxel thick, so "thin" and "shallow" stop discriminating.
- **The face and skull base will be wrong** — sinuses, thin orbital bones and
  dentition break the shell model.
- **Spine and neck will not work at all** (bright marrow, thin cortex — a
  different problem). Gated off by region.

It is a plausibility rendering, not a segmentation, and the UI says so.

---

## MR acquisition probe

New model type, read once per series from the first decoded instance — mirroring
the `modality_sent` guard at
[series_worker.rs:339-347](../app/series_worker.rs#L339-L347):

```rust
pub struct MrAcquisition {
    pub weighting:      SequenceWeighting, // T1 | T2 | ProtonDensity | Flair | Stir | Unknown
    pub fat_suppressed: bool,
    pub region:         AnatomicRegion,    // Head | Neck | Spine | Other | Unknown
    pub tr_ms:          Option<f64>,
    pub te_ms:          Option<f64>,
    pub ti_ms:          Option<f64>,
}
```

### Tags

Declared as `const TAG_*: Tag = Tag(0xGGGG, 0xEEEE);` per file per the repo
convention — **not** via `dicom_dictionary_std::tags`:

| Tag | Name |
| --- | --- |
| (0018,0080) | RepetitionTime |
| (0018,0081) | EchoTime |
| (0018,0082) | InversionTime |
| (0018,0020) | ScanningSequence |
| (0018,0021) | SequenceVariant |
| (0018,0022) | ScanOptions |
| (0018,0015) | BodyPartExamined |
| (0008,103E) | SeriesDescription |

Read with the house pattern
[`element_opt(TAG).ok().flatten().and_then(…)`](../app/series_worker.rs#L155-L159).
`element()` returns a `Result` and cannot be `and_then`-chained into an `Option`.

**(0018,0024) SequenceName is deliberately not used.** It is a vendor-specific
pulse-sequence identifier (`*tfl3d1_16ns`, `ep2d_diff`), not a weighting, and is
not comparable across Siemens / GE / Philips.

### Cascade

Keep TR/TE/TI as `Option<f64>`; do **not** default them to `0.0`. Missing must
stay distinguishable from zero, or the log cannot explain an `Unknown`.

1. **`TI ∈ [700, 1300] ms` ⇒ T1, overriding the TR/TE rule.** MPRAGE and BRAVO
   are the most T1-weighted sequences there are, but vendors write a *shot* TR of
   ~1900–2300 ms into (0018,0080); a plain TR/TE cascade calls that Proton
   Density. This override is the single most important rule in the classifier.
2. `TI ∈ [100, 250] ms` with long TR ⇒ **STIR** ⇒ `fat_suppressed = true`.
3. `TI > 1500 ms` ⇒ **FLAIR**, on TI **alone** — not on TI *and* a description
   containing "FLAIR". Siemens writes `TIRM` or `dark-fluid` and would be missed.
4. Otherwise the TR/TE grid: `TR<1000 & TE<30` ⇒ T1; `TR≥1500 & TE≥60` ⇒ T2;
   `TR≥1500 & TE<30` ⇒ PD; else fall through to text.
5. `fat_suppressed` also when ScanOptions carries `FS` / `FSAT` / `SFS`, or the
   description carries `STIR` / `SPIR` / `SPAIR` / `FATSAT` / `TIRM` / `DIXON`.

### Text matching

Token-based, reusing [`tokens` and `fold`](../ui/mpr_viewer/body_region.rs#L245-L255)
from the body-region matcher — **never** `str::contains`:

- `.contains()` is the exact bug that module's `ear_does_not_match_heart` test
  pins. `"T2 FLAIR"` hits `contains("T2")` and returns T2, never reaching the
  FLAIR arm — so **FLAIR and STIR are checked before the generic T1/T2**.
- **`FSE` and `SPACE` are excluded from the vocabulary.** They are readout
  trains, not contrast: a "T1 FSE" is T1-weighted, and T1-SPACE exists. Mapping
  either to T2 is simply wrong.
- Kept for T1: `MPRAGE`, `FSPGR`, `BRAVO`, `TFL`.

Region comes from BodyPartExamined with a SeriesDescription fallback.

### What the probe is used for

1. **Gate the skull attempt to `region ∈ {Head, Unknown}`.** Never attempt it on
   spine, knee or abdomen MR. Log the refusal.
2. **`fat_suppressed` ⇒ relax the outer half of the sandwich** (the scalp is dark,
   so bright–dark–bright cannot hold there) and emit a low-confidence warning.
3. **`weighting` sets `band_max`** in criterion 3: T1's dark CSF merges with the
   skull so the dark band runs deeper (≈14 mm); T2's bright CSF bounds the inner
   table sharply, so a tighter ≈10 mm is more selective. `Unknown` takes the
   conservative wide value.

Everything the probe decided goes into one `[3D]` log line, so a bad render can be
explained without a debugger.

---

## Settings

Add `mr_bone_surface: bool` (default `false`) to `AppSettings`
([settings.rs:57-66](../config/settings.rs#L57-L66)), with a checkbox in
`show_3d_tab` ([settings_dialog.rs:752-788](../ui/settings_dialog.rs#L752-L788))
labelled **"Estimate bone surface on MR (experimental)"**, tooltip naming the
resolution and skull-base limits above.

Unlike `show_bone_surface`, which is display-only, this one must **trigger a
rebuild** — the mesh does not exist until it is switched on. Mirror
`iso_smoothing` exactly: a `mr_bone_surface_changed` flag in the dialog (pattern
at [settings_dialog.rs:770-773](../ui/settings_dialog.rs#L770-L773)) →
`ThreeDState::invalidate()` (pattern at
[viewer_volume.rs:56](../ui/mpr_viewer/viewer_volume.rs#L56)).

---

## Implementation steps

1. **[model/mr_acquisition.rs](../model/mr_acquisition.rs)** (new) —
   `MrAcquisition`, `SequenceWeighting`, `AnatomicRegion`, and a pure
   `classify(tr, te, ti, scan_options, scanning_sequence, description, body_part)`
   with no DICOM types in its signature, so it is directly unit-testable. Export
   from [model/mod.rs](../model/mod.rs).

2. **Probe plumbing** — the path `modality` already takes, six sites:
   [series_worker.rs:155-186](../app/series_worker.rs#L155-L186) (read the tags
   beside the existing modality read; add the field to the decoded-frame struct)
   → new `TaskResult::SeriesViewerMrAcquisition` in
   [types.rs:190-196](../app/types.rs#L190-L196) →
   [task_handler/mod.rs:180](../app/task_handler/mod.rs#L180) →
   [task_handler/mpr.rs:121-128](../app/task_handler/mpr.rs#L121-L128) (stage into
   `viewer.pending`) →
   [viewer_volume.rs:124-135](../ui/mpr_viewer/viewer_volume.rs#L124-L135) (drain)
   → an `ImageVolume::mr` field set at
   [mpr.rs:379-384](../app/task_handler/mpr.rs#L379-L384).

   *A new message rather than widening `SeriesViewerModality`:* modality is seeded
   early from **series-level** metadata at
   [tree_actions/mod.rs:174-178](../app/tree_actions/mod.rs#L174-L178), which has
   no instance tags to offer; widening would force that site to invent empty MR
   params. Mirror the read in
   [rtstruct_worker.rs:503-509](../app/rtstruct_worker.rs#L503-L509).

3. **[three_d/mask.rs](../ui/mpr_viewer/three_d/mask.rs)** (new) — `iso.rs` is
   already 692 lines and the repo splits files at that scale. Pure functions over
   flat `&[bool]` / `&[f32]` in the `iso.rs` layout, no egui and no DICOM:
   `binarize`, `components_above_fraction`, `fill_cavities`, `open_at_radius`,
   `close_at_radius`, `mask_to_sdf`, `sandwich_test`. Register in
   [three_d/mod.rs:15-18](../ui/mpr_viewer/three_d/mod.rs#L15-L18).

4. **[structure_mesh/sdf_mask.rs:117](../ui/mpr_viewer/structure_mesh/sdf_mask.rs#L117)**
   — widen `euclidean_distance_transform` from private to
   `pub(in crate::ui::mpr_viewer)` and re-export from `structure_mesh/mod.rs`. No
   behaviour change.

5. **[three_d/iso.rs](../ui/mpr_viewer/three_d/iso.rs)** — three-way
   `IsoStrategy`; new `MrAnatomy` arm calling into `mask.rs`; Otsu moved ahead of
   the blur; `box_blur_3d` retargeted onto the SDF for that arm; `mr_bone_surface`
   and `MrAcquisition` threaded through `spawn_iso_build` / `build_iso_surfaces`.
   **Leave the `Ct` and `Otsu` arms byte-for-byte alone.**

   Also fix the stale doc comment at
   [iso.rs:20-23](../ui/mpr_viewer/three_d/iso.rs#L20-L23), which still claims the
   Otsu strategy "places a second 'dummy bone' threshold at a high percentile of
   the foreground voxels" — the code has not done that since the MR arm was
   reduced to a single envelope.

6. **Settings** — [config/settings.rs](../config/settings.rs),
   [ui/settings_dialog.rs](../ui/settings_dialog.rs), and the invalidate hook at
   [viewer_volume.rs:56](../ui/mpr_viewer/viewer_volume.rs#L56).

7. **[info_pane/three_d_pane.rs](../ui/mpr_viewer/info_pane/three_d_pane.rs)** —
   pass the new flag at the call site
   ([lines 90-96](../ui/mpr_viewer/info_pane/three_d_pane.rs#L90-L96)); change the
   two hardcoded "…from the CT volume…" strings
   ([lines 143-146](../ui/mpr_viewer/info_pane/three_d_pane.rs#L143-L146)) to read
   "image volume".

8. **[doc/mpr_viewer.md](../../doc/mpr_viewer.md)** — the "3D Pane" section
   (lines 170-180) says the view is built "from the CT volume" and describes only
   the CT skin/bone pair; it never mentioned the MR envelope, so it is already
   behind the code. Document both paths and the new setting. User docs for
   *Surface smoothing* and *Show bone iso-surface* appear to be missing entirely —
   add them while there.

### Where it landed

*(to be filled in after implementation)*

| Piece | File |
| --- | --- |
| | |

---

## Testing

`cargo build`, `cargo clippy --all-targets`, `cargo test`. Every new test is
synthetic and machine-independent — no fixture paths, no env-var opt-ins needed.

### Unit — `mr_acquisition.rs`

1. `mprage_is_t1_despite_long_tr` — `TR=2300, TE=3, TI=900` ⇒ T1, **not** PD.
2. `siemens_dark_fluid_is_flair` — `TI=2500`, description `"t2_tirm_tra_dark-fluid"`.
3. `stir_sets_fat_suppressed` — `TI=160` with long TR.
4. `t2_flair_does_not_classify_as_t2` — pins the `.contains()` ordering trap.
5. `fse_and_space_do_not_imply_t2` — `"T1 FSE"` ⇒ T1; `"T1_SPACE"` ⇒ T1.
6. `scan_options_fs_sets_fat_suppressed`.
7. `region_falls_back_to_description_when_bodypart_is_blank`.
8. `missing_tags_classify_as_unknown_not_zero`.

### Unit — `mask.rs`

9. `cavity_fill_closes_an_interior_void`.
10. `cavity_fill_survives_a_patient_touching_the_border` — ball clipped at the FOV
    edge; interior still filled, nothing leaks. **Catches the padding bug.**
11. `components_keep_a_body_severed_by_a_blank_slice` — both halves retained.
12. `components_drop_speckle`.
13. `opening_separates_a_shell_from_a_blob`.
14. `sandwich_rejects_a_void_open_to_air`.

### End-to-end — `iso.rs`

15. `mr_envelope_is_a_single_closed_surface` — synthetic head phantom (bright
    ball, thin dark shell inside it, one dark "sinus" blob). Skin AABB matches the
    outer ball; triangle count far below the current nested-shell output.
16. `mr_envelope_is_not_inside_out` — sample a face normal against the outward
    radial direction. **Pins the SDF polarity.**
17. `mr_skull_finds_the_shell_and_not_the_sinus`.
18. `skull_is_not_attempted_outside_the_head` — the region gate.
19. The two existing CT pins
    ([iso.rs:676](../ui/mpr_viewer/three_d/iso.rs#L676),
    [iso.rs:686](../ui/mpr_viewer/three_d/iso.rs#L686)) must pass **unmodified** —
    the regression guarantee for the untouched CT path.

### Manual GUI checklist

The user verifies; use the `find-test-data` skill to locate datasets and the `run`
skill for launch steps.

1. MR head series → 3D pane. One clean closed envelope; no internal clutter
   visible through the translucent skin; no floating speckle; table and coil gone.
2. Rotate — shading reads outward-lit, not inside-out.
3. *Settings → 3D → Surface smoothing*: Coarse / Medium / Smooth still visibly
   differ on the MR path.
4. Enable *Estimate bone surface on MR*; the pane rebuilds. Judge the result
   against the source images, and capture the `[3D]` log lines either way — they
   carry the probe verdict, threshold, component histogram and per-stage voxel
   counts.
5. A T1 (MPRAGE) and a T2 of the same patient — the probe logs each correctly and
   both envelopes agree closely.
6. A STIR or fat-sat series — `fat_suppressed` detected, low-confidence warning
   present.
7. Non-isotropic MR (4–5 mm slices) — envelope fine, skull poor; confirm it fails
   *visibly* rather than plausibly.
8. Spine MR — the skull attempt is refused and logged, not attempted.
9. **CT regression** — unchanged, skin and bone.
10. **RTDOSE regression** — unchanged.
11. MR with a known missing instance — the body must not lose a half.

---

## Risks

- **Skull extraction may simply not be good enough.** Still the most likely
  outcome on clinical MR, and the reason it ships off by default, labelled
  experimental, with every parameter in one const block. If real data says it is
  hopeless, deleting the arm costs one function — the envelope work, which is the
  actual fix for the reported symptom, stands on its own.
- **The probe is a heuristic over vendor-inconsistent tags** and will misclassify
  some sequences. Consequences are bounded by design: it picks one depth
  constant, relaxes one sandwich side, and gates by region. Nothing it decides
  silently changes the envelope, and every decision is logged.
- **Cost** — roughly six distance transforms over up to 6M voxels, two for the
  envelope and four more for the skull. Already off the UI thread on rayon;
  per-stage timing is logged. If the skull path is slow, lower *its* voxel budget,
  not the envelope's.
- **The 5 % component rule is a heuristic.** A genuinely detached body part
  smaller than 5 % of the trunk would be dropped. Deliberate — the alternative
  reinstates the speckle the rule exists to remove.
- **Deliberately not mitigated:** MR bias-field / coil-sensitivity inhomogeneity.
  A single global Otsu can under-segment where coil sensitivity falls off,
  typically the lower neck. Per-slice Otsu would trade that for slice-to-slice
  threshold jitter and visible banding in the surface, which is worse. If it shows
  up on real data, the fix is a smooth low-order bias correction — its own plan.
