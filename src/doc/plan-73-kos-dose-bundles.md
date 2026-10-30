# Plan 73 — RT Bundles from Clinical Baselines (dose as Parametric Map)

## Goal

Some planning systems export the clinically relevant result of a treatment plan
without the standard RT trio. The plan itself is vendor-private (modality `RT`,
SOP class Raw Data / private objects), but three parts of it are standard:

- **the dose**, a *Parametric Map* (`1.2.840.10008.5.1.4.1.1.30`) with modality
  `RT`, series description `RTDoseVolume`, Dose Type (3004,0004), and a Real
  World Value Mapping in Gy;
- **the structures**, as Segmentation instances (`SEG`, "Objects");
- **the container**, a Key Object Selection (`KO`, series description
  `ClinicalBaselines`, document title "Clinical Baseline") that references the
  dose, the SEGs, the REGs that place them, the image sets (through nested
  "3-D Scans" KOS) and the private plan objects.

This plan turns such a KOS into an **RT Bundle**: it shows up in the Patient
Overview's RT Bundles list and timeline, and *View* opens the MPR viewer with
the dose, the structures and the DVHs in the existing panes. The private plan
is not interpreted: there are no beams, no MLC, no BEV for these bundles.

Out of scope: interpreting any private object; the `DVH_DOSEVOLUME` cutouts
(see Evaluation); summing doses across frames of reference.

## Evaluation

### The data

`Multiple Brain Mets SRS_ThreeMetastases` is in the filesystem index, but its
files are gone: they were indexed from a `dicom-browser-zip-*` temp extraction
that no longer exists. What the index still holds (references, series) was
evaluated; headers were read from three datasets with the same shape that are
on disk:

| Patient (index) | Location | Notes |
|---|---|---|
| `DEMO^Multiple Brainmets SRS` | connection `MBMDualLayerWithJaws` | one baseline, 1 `RTPLAN_DOSE` + 21 `DVH_DOSEVOLUME`, 20 SEGs on MR |
| `Duesseldorf` | `C:\tmp\Duesseldorf_Retreatment` | retreatment: 34 baselines, 93 dose PMs, many FoRs |
| `MMRO22A10BR^Brainlab AG` | OneDrive `HDSSTestData` | 42 dose PMs |

Across the whole index, **only `ClinicalBaselines` KOS reference Parametric
Maps** (33 KOS, 9 patients). Detection can be content-based (“a KOS that
references a dose PM”) without a description string, and it matches nothing
else.

### The dose Parametric Map

Read from the files (all three datasets):

- `Modality` `RT`, `ImageType` `DERIVED\PRIMARY`, `DoseType` `PHYSICAL`. No
  Dose Summation Type, no Dose Units, no Referenced RT Plan, no Referenced
  Series: **nothing links the dose to a plan or an image series** except the
  Frame of Reference UID and the KOS.
- Multi-frame, enhanced layout: Shared FG › Pixel Measures (spacing, thickness),
  Shared FG › Plane Orientation, Per-frame FG › Plane Position + Frame Content.
  No top-level IPP/IOP, no Grid Frame Offset Vector.
- Pixels: **Float Pixel Data (7FE0,0008)**, 32 bit, explicit VR LE. No
  (7FE0,0010). Shared FG › RWVM: slope 1, intercept 0, unit `Gy` (UCUM),
  LUT Label `Doses`, double-float first/last value mapped; Pixel Value
  Transformation 1/0 as well.
- Orientation is not always the identity: `[-1,0,0, 0,-1,0]` (frames ascending
  in z) and `[-1,0,0, 0,1,0]` (frames *descending* in z) both occur.
- **Content Label (0070,0080)** names the role:
  - `RTPLAN_DOSE` — the full dose of the plan (e.g. 278×240×269 at 1 mm);
  - `DVH_DOSEVOLUME` — small high-resolution cutouts (9–158 frames, 0.5–1 mm),
    one per structure, **each in the frame of reference of the structure's
    SEG** (e.g. the MR), i.e. already resampled through the registration. They
    exist for the vendor's DVH accuracy. We resample internally, so they are
    ignored — and must never be taken for the plan dose;
  - `LABEL` — in the Duesseldorf retreatment the doses of *earlier* treatments
    ("Doses of Previous Treatments"), each in its own planning CT's FoR, and
    referenced by later baselines. They are real doses, not cutouts.

### The KOS

- Document title "Clinical Baseline"; references in Current Requested
  Procedure Evidence (0040,A375), and content tree.
- A baseline references: 1 `RTPLAN_DOSE` + N `DVH_DOSEVOLUME`, the SEGs, the
  REGs (`Image Fusions`, spatial), 1–9 nested "3-D Scans" KOS (the image sets),
  sometimes an **earlier** `ClinicalBaselines` KOS (which holds e.g. the CT's
  body SEG — `TissueModels`), and ~10–20 private `RT` objects.
- Versions: the same baseline may be stored more than once (Brain Mets: two
  instances of series 17, identical references); a later plan's baseline may
  reference earlier ones.
- Mixed case: Brain Mets' second study has a baseline that references a
  **standard** RTPLAN + RTSTRUCT + RTDOSE (`ThreeMetsPlan`) *and* a dose PM
  and 14 SEGs.

### Frames of reference — the core difficulty

DEMO^Multiple Brainmets SRS:

| FoR | Holds |
|---|---|
| `…687.294952.2` | planning CT; **the `RTPLAN_DOSE`**; 1 SEG (body, nested baseline) |
| `…687.652988.2` | MR `tra KM`; **all 20 target/OAR SEGs**; the DVH cutouts; REG |
| `…688.962119.2` | MR T2 / FLAIR; REG |

Duesseldorf baseline `_390`: dose on `CT_Planung1_1mm` FoR, SEGs on two MR
FoRs. So **structures and dose are in different frames as the normal case**,
linked by the spatial REG the KOS references.

### What exists today, and what is wrong

- `kos_worker::load_kos_into_mpr` already composites SEG, RTSTRUCT, RTDOSE
  and images, with alternate backgrounds placed by REG (`build_alt_bases`,
  `ForGraph`). It is the right foundation. But:
  1. **It places every SEG/RTSTRUCT/dose in the canvas frame without a FoR
     check.** For these baselines the MR SEGs would be drawn on the CT (or the
     CT dose on the MR) in their own patient coordinates — silently wrong. A
     bug today for any multi-FoR KOS.
  2. **`seg_worker::is_image_sop_class` counts a Parametric Map as an image.**
     The KOS viewer can pick the `RTDoseVolume` series (with DVH cutouts in
     several FoRs) as a background image group.
  3. Opening a baseline today therefore cannot show the dose at all (RTDOSE
     only) and may show structures misplaced.
- `dose_worker::decode_dose_object` reads RT Dose only: top-level IPP/IOP,
  Grid Frame Offset Vector, integer (7FE0,0010) × Dose Grid Scaling. Its
  `frame_lattice` (descending/uneven frames) and everything downstream of
  `DecodedDose` (overlay, primary volume, selection, summation, DVH, isodose)
  are reusable as is.
- The RT bundle sweep (`rt_bundle_worker`, `assemble_bundles`, plan-37 cache)
  knows RTPLAN/RTSTRUCT/RTDOSE only; `RtKind` has three kinds; `RtBundle` has
  plan / structure set / doses.
- `deface.rs` already recognises "Parametric Map with modality RT" as dose.
- No code transforms a `Structure3D` by a rigid matrix. SEG voxels are turned
  into patient-mm centres and re-gridded (`seg_worker::voxel_patient_mm` →
  `build_axis_aligned_grid`) — the natural hook.

## Decisions (agreed with the user)

| Question | Decision |
|---|---|
| What makes a dose PM | SOP class `…1.1.30`, and a RWVM (shared or per-frame) whose unit is `Gy` (UCUM), and Dose Type (3004,0004) present. Modality `RT` is expected but not required. |
| Role | Content Label `DVH_DOSEVOLUME` → cutout, ignored everywhere. Any other label → a dose; `RTPLAN_DOSE` is the bundle's primary dose. |
| What makes a baseline bundle | A KOS that references (transitively through nested KOS) at least one dose PM that is not a cutout. Content-based; the series description is shown but not tested. |
| Versions | Only the newest baseline is used (Content Date/Time, then Instance Number, then SOP UID); older versions of it are dropped without a trace. "The same baseline" = same primary dose PM: a baseline with a *different* primary dose is a different plan (e.g. an earlier treatment) and gets its own bundle. |
| Baseline that also references a standard RTPLAN / RTSTRUCT / RTDOSE | The two representations are **not mixed**. The standard trio forms its bundle as today (plan / structure set / RT Dose); the baseline forms its own bundle from its dose PM, SEGs and REGs, and ignores its references to standard RT objects. A patient can thus show both bundles for one treatment. |
| Canvas of the viewer | The image set **in the dose's FoR** (the planning CT), as for every RT bundle. Other image sets (MR) are alternate backgrounds via REG, as in plan-52/KOS. Fallback without such an image set: the dose as primary volume. |
| Structures in another FoR | Transformed into the canvas FoR through the KOS's spatial REGs (`ForGraph`). Not connected → not shown, listed with a warning. Never drawn untransformed. Deformable REGs are not used. |
| RTSTRUCT in another FoR | Not shown (warning) in this plan — the baselines seen carry SEGs only. Follow-up. |
| `LABEL` doses in other FoRs (retreatment) | Listed in the dose selection; a dose whose FoR is not the canvas's is resampled through the REG when selected, or disabled with a reason when unconnected. Summing them is out of scope. |
| Bundle label / date | KOS document title + Content Date/Time, e.g. "Clinical Baseline 2026-05-12 10:48"; sort key from the KOS Content Date/Time. |
| Bundle key | SOP UID of the primary dose PM (stable across baseline versions). |
| "✓ complete" | Never (no standard plan). The row shows a "Baseline" badge instead. |

## Design

### 1. Dose PM recognition and decoding — `dose_worker`

New module `src/app/dose_worker/parametric_map.rs` (turn `dose_worker.rs`
into `dose_worker/mod.rs`; it is 1200 lines already):

- `pub(super) fn dose_pm_role(obj) -> Option<DosePmRole>` with
  `enum DosePmRole { Dose { content_label: String }, DvhCutout }` — the pure
  recognition rule above. Header-only objects suffice (nothing past 5200,9230
  is needed).
- `pub(super) fn decode_dose_pm_object(obj) -> Result<(DecodedDose, String), String>`:
  - geometry from Shared FG › Pixel Measures / Plane Orientation (per-frame FG
    as fallback for either), per-frame Plane Position for each frame;
  - frame offsets = `(IPP_k − IPP_0) · normal`, fed to the existing
    `frame_lattice` → descending and uneven stacks come out right, the origin
    is shifted to the lowest plane exactly as for RT Dose;
  - pixels: Float Pixel Data (7FE0,0008) f32, Double Float (7FE0,0009) f64,
    or integer (7FE0,0010) through the existing `dose_grid_from_pixels`; then
    the RWVM `value × slope + intercept` (skip when 1/0);
  - `ImageVolume { modality: "RTDOSE", iop: Some(iop), … }` so the 3D pane,
    isodose and DVH treat it as dose;
  - the returned comment is the Content Label (`RTPLAN_DOSE`).
- `decode_dose` dispatches on SOP class, so `load_dose_overlay`,
  `load_dose_as_primary` and `load_dose_selection` accept PMs unchanged.
- `seg_worker::is_image_sop_class`: add `…1.1.30` to `NON_IMAGE` *for the KOS
  path*: the KOS `classify` gets a `RefKind::ParametricMap` that is routed
  after a header read (dose → dose, cutout → skip, anything else → skip with
  `debug!`).

### 2. Cross-FoR placement — `kos_worker` (benefits every KOS)

- `ParsedSegInstance` gains `frame_of_reference_uid`; `ParsedRtStruct` uses
  the one it already reads.
- After the canvas is built (its FoR is `Background::reference_for_uid`), build
  one `ForGraph` from the KOS's spatial REGs (they are fetched once and shared
  with `build_alt_bases`).
- Per SEG: same FoR → as today. Different FoR with a transform → transform
  in **patient mm, before** the MPR-local shift (the "two coordinate frames"
  invariant: `materialize_*` still shifts exactly once). No transform →
  skipped, counted, and reported in the tab status ("5 structures not shown:
  frame of reference not registered to the image").
- SEG transform: `model::seg_mask::transform_rigid(mask, m) -> SegMask`
  (pure). Inverse mapping, nearest neighbour: compute the transformed AABB,
  lay an axis-aligned grid over it at the source spacing, and for each target
  voxel sample the source mask at `m⁻¹ · p`. No holes under rotation, unlike
  forward splatting. Identity matrix → returns the input unchanged.
- Dose overlays get the same FoR check: same FoR → as today; other FoR with a
  transform → resample onto the canvas-aligned grid with the existing
  trilinear `sample_dose` (new `resample_rigid(dose, m)` next to
  `resample_and_sum`); unconnected → not loaded, warned.
- Structure index identity is preserved: transformed or not, structures are
  appended in the same order; skipped ones are simply never appended (they do
  not reach `MprViewer.structures`).

### 3. Canvas choice for a dose baseline — `kos_worker`

`choose_reference_group` gets an optional "anchor FoR". For a baseline bundle
the anchor is the primary dose's FoR; the group whose FoR matches wins (read
one header per image group when the FoR is not known yet). Without a match,
the dose becomes the primary volume (existing path (d)). The plain KOS viewer
keeps its current rule (overlay source series first).

### 4. Model — `src/model/rt_bundle.rs`

- `RtDoseInfo` gains `encoding: DoseEncoding { RtDose, ParametricMap }` and
  `content_label: String`. `is_plan_family()` is true for a PM whose label is
  `RTPLAN_DOSE`. `selection_label()` shows the label for PMs.
- New `KosInfo { sop_uid, study_uid, series_uid, sop_class_uid, title,
  series_description, content_date, content_time, instance_number,
  refs: Vec<KosRefInfo> }` with `KosRefInfo { sop_uid, sop_class_uid,
  study_uid, series_uid }` (direct references only).
- `RtBundle` gains `baseline: Option<BaselineInfo>`: the newest KOS and its
  transitively expanded references grouped as SEG / REG / image series /
  cutout count / private object count. References to standard RTPLAN /
  RTSTRUCT / RTDOSE are not carried (decision: representations not mixed).
- `assemble_bundles` takes `&[KosInfo]` as a fourth ingredient and stays pure.
  New rule 4, after the existing three:
  1. expand each KOS transitively over the known `KosInfo`s (cycle guard);
  2. keep KOS whose expansion contains a non-cutout dose PM;
  3. group by primary dose UID (the `RTPLAN_DOSE`, else the first dose PM in
     reference order); per group keep only the newest KOS; one bundle each;
  4. a baseline's references to standard RT objects play no part: it never
     joins, claims or alters a plan / structure set / RT Dose bundle, and
     those bundles never pick up a dose PM or SEG;
  5. a dose PM never becomes an orphan dose bundle under rule 3 — dose PMs
     only enter bundles through a KOS. Cutouts never enter a bundle.
  Order stays deterministic: baseline bundles after the existing ones, in KOS
  sort-key order.

### 5. Discovery — `rt_bundle_worker`

- Phase A also lists series with modality `KO` and `RT`. For `RT` series,
  instance query; keep only SOP class `…1.1.30`. Private `RT` objects are
  never retrieved.
- **Gate:** KOS are read only when the scope holds at least one PM. Without
  PMs, nothing changes for existing archives (no extra retrieval).
- PMs: header-only read (stop before group 7FE0), extract `RtDoseInfo` via a
  new `extract::dose_pm_info` (FoR, extent from per-frame positions, `DoseGrid`,
  role/label, units `GY`). Cutouts are cached too (role stored) so they are
  not re-read on every open. Where the backend supports extra return keys
  (plan-68), requesting Content Label (0070,0080) in the instance query lets
  the sweep skip cutout headers entirely — optional optimisation.
- KOS: full read (they are small), `KosInfo` via the reference extraction
  that `kos_worker` already has — move `extract_evidence_refs` /
  `extract_content_refs` to a shared `app/kos_refs.rs` used by both. The
  filesystem backend can answer from `instance_references` without a read
  (same mechanism as plan-57's query resolution).
- Preview pass: the card preview renders the primary dose PM like an RTDOSE
  (it needs the full grid → `decode_dose_pm_object`), outlines from SEGs are
  a follow-up.

### 6. Cache — `rt_bundle_cache`

- `rt_dose`: two new columns `encoding`, `content_label`. Old rows (all
  RT Dose) read back as `RtDose`/`''`. Follow the existing column-addition
  pattern in `schema.rs` (`ALTER TABLE … ADD COLUMN` guarded by a column
  check, since tables are created `IF NOT EXISTS`).
- New table `rt_kos` (identity/bookkeeping prefix as the others + scalar
  fields + `refs_json`), `RtKind::Kos`. `diff_scope` treats it like the
  other kinds.

### 7. Opening — `tree_actions`

New `TreeAction::ViewBaselineBundle { pi, kos: RetrieveRef, primary_dose_sop,
… }`. It opens an MPR tab (`push_tab`, `TabId`-addressed), spawns a new
`kos_worker::load_baseline_into_mpr` (shares steps 1–9 of
`load_kos_into_mpr`, with the dose-FoR canvas and *without* loading doses
itself) and, in parallel, `load_dose_selection` for the initial dose with the
`FirstImageGate` exactly as the RTSTRUCT bundle path does. Then
`init_dose_selection(bundle.doses, …)`, `set_loaded_instances` (KOS, dose,
SEG series), `set_rt_bundle_display_info`. No `spawn_rtplan_load`.

### 8. UI — RT Bundles list / tree (plan-72) and timeline (plan-71)

```
▾ ◆ Clinical Baseline 2026-05-12 10:48                 Baseline   [View]
  ▾ Dose  RTPLAN_DOSE · PHYSICAL · Parametric Map │ 278×240×269 · 1 mm · Gy
      DVH dose volumes: 21 (not used)                                (grey)
  ▸ Structures  20 segments in 3 SEG series · on MR tra KM (registered)
  ▸ Images  CT Kopf Nativ Weich 1.0 (dose frame) · MR tra KM · MR t2 …
    Plan  vendor-private, not shown                                  (grey)
```

The timeline gets the bundle through the same `RtBundle` list; its date is the
KOS date. `matches_filter` also searches the KOS title and the content label.

## Steps

1. **Dose PM decode** (§1) + unit tests. Lets "View" on a KOS show PM doses
   already, and fixes the PM-as-image misclassification.
2. **Cross-FoR placement** in the KOS viewer (§2) + tests. Fixes the silent
   misplacement for every multi-FoR KOS.
3. **Model + assembly** (§4) + tests.
4. **Discovery + cache** (§5, §6) + cache tests.
5. **Open path + canvas choice** (§3, §7).
6. **UI** (§8), timeline check.
7. Docs: `doc/` user documentation (RT Bundles: baselines), update
   `find-test-data` skill catalogue with the three datasets above.

Each step builds, passes clippy and tests on its own; steps 1–2 are useful
without the rest.

## Tests

Synthetic, machine-independent:

- `dose_pm_role`: `RTPLAN_DOSE` / `LABEL` → dose; `DVH_DOSEVOLUME` → cutout;
  non-Gy RWVM, missing Dose Type, non-PM class → `None`.
- `decode_dose_pm_object`: float pixels; double-float; integer + RWVM slope;
  frames descending in z with IOP `[-1,0,0,0,1,0]` (origin at the lowest
  plane, values not mirrored); IOP `[-1,0,0,0,-1,0]`; shuffled frame order.
- `transform_rigid`: identity → unchanged; pure translation → voxel count
  equal, AABB shifted; 90° rotation about z → voxel count equal, no holes.
- `resample_rigid` (dose): translation shifts the maximum by the expected mm.
- KOS FoR routing: SEG in canvas FoR kept; in a registered FoR transformed;
  in an unconnected FoR skipped and counted.
- `assemble_bundles` rule 4: dose-less KOS → no bundle; nested KOS expansion
  supplies the dose; two versions → one bundle, newest wins, the older leaves
  no trace; two baselines with different primary doses → two bundles; KOS
  that also references a standard RTPLAN/RTSTRUCT/RTDOSE → the plan bundle is
  exactly what it would be without the KOS, and the baseline bundle has no
  RT Dose in `doses`; cutouts never in `doses`; cycle guard; deterministic
  order.
- Cache: round-trip of `KosInfo` and the new dose columns; an old-schema
  `rt_dose` row reads back as `RtDose`.
- Opt-in real file: `PM_DOSE_TEST_FILE` (no-op when unset) decodes and checks
  grid size, finite max in Gy.

## Manual test checklist (user)

Datasets: connection `MBMDualLayerWithJaws` (`DEMO^Multiple Brainmets SRS`),
`C:\tmp\Duesseldorf_Retreatment`, `MMRO22A10BR^Brainlab AG`. Re-import the
`Multiple Brain Mets SRS_ThreeMetastases` zip to test that patient — its
indexed files no longer exist.

1. DEMO: Patient Overview → RT Bundles lists one "Clinical Baseline" bundle,
   badge "Baseline", no "✓". The tree shows the dose (RTPLAN_DOSE,
   278×240×269-ish, Gy), 21 DVH volumes greyed, 20+1 structures.
2. View: canvas is the CT; the dose wash sits on the CT where the targets
   are; the 20 MR SEGs sit on the metastases (compare with the MR as
   alternate background in the Images pane); the body SEG matches the CT.
3. DVH pane: curves for the targets; the target's D-max is plausible
   (comparable to the prescription the private plan implies).
4. Isodose / 3D: isodose surfaces and structures render; dose max in the
   legend is in Gy.
5. Generic KOS viewer (tree → View on the ClinicalBaselines KO): same
   placement, no PM series offered as background.
6. Brain Mets (after re-import), second study: the standard `ThreeMetsPlan`
   bundle is unchanged (RTSTRUCT + RT Dose, no SEGs, no PM dose), and a
   separate "Clinical Baseline" bundle shows the PM dose and the 14 SEGs.
   First study: its two identical baselines give one bundle.
7. Duesseldorf: several baselines appear, only the newest of each; a baseline
   whose structures are in an unregistered FoR shows the warning instead of
   misplaced structures. The retreatment baseline lists the previous-treatment
   (`LABEL`) doses in the dose selection.
8. A patient without PMs (e.g. `kwirIInOpdkjAREB`): bundle list unchanged, no
   extra retrieval in the log.
9. Re-open the overview: bundles come from the cache instantly (no PM header
   re-read in the log); Rescan re-reads them.

## Follow-ups (not in scope)

- RTSTRUCT in another FoR (transform contours, or rasterise first).
- Card preview outlines from SEGs.
- Dose summation across FoRs (retreatment composite) — needs deformable or
  rigid resampling and a clinical decision about it.
- Opening a dose PM directly from the tree ("View dose" on an `RT` series
  whose instances are dose PMs); today `modality.rs` maps `RT` to no viewer.
