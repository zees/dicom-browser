# Plan 40 — Transparent isodose surfaces in the 3D pane

Status: **implemented** (2026-09-10). A per-viewer toggle for translucent
isodose shells in the MPR 3D pane, with the transparency edited from the
checkbox's hover tooltip.

## As built — two deviations from the plan below

1. **Per-shell alpha ramp.** The plan gave every shell `base_color.a = 1.0` and
   let the global alpha do all the work. In practice a six-level nested set is
   a wall: each shell contributes two blended faces (the blend pipeline does not
   write depth), so at a flat 0.35 the hot spot sits behind ten of them and
   disappears. Shells now carry a base alpha ramped `0.55 → 1.0` from the
   coolest to the hottest level, which the slider still scales as a whole — one
   slider, one meaning ("how solid is the dose"), a legible picture. The ramp is
   a single expression in `gpu.rs`; deleting it restores the flat behaviour.
2. **The tooltip reports built shells, not requested levels.** The top stop sits
   at the grid maximum and normally has no surface, so the requested count
   over-promised by one.

## Goal

The 3D pane today renders skin/bone iso-surfaces, RT structure meshes, and beam
geometry — but **not dose**. Dose is 2D-only (the wash composited per slice in
[slice_extraction/dose.rs](../ui/mpr_viewer/slice_extraction/dose.rs)).

Add a third checkbox under *Display treatment beams* / *Display setup beams* /
*Show bone iso-surface* / *Show skin iso-surface* in
[three_d_pane.rs:11-18](../ui/mpr_viewer/info_pane/three_d_pane.rs#L11-L18):

```
[x] Display treatment beams          (only with an RT plan)
[x] Display setup beams              (only with an RT plan)
[x] Show bone iso-surface
[x] Show skin iso-surface
[ ] Show isodose surfaces            ← new, only with a visible dose overlay
        └─ hover ─▶ ┌──────────────────────────────┐
                    │ Isodose transparency          │
                    │ [======●=========]  [ 35 %]   │
                    │ 5 levels from the dose wash   │
                    └──────────────────────────────┘
```

---

## Decisions (settled with the user)

### 1. Levels come from the dose-wash colour stops

One shell per `DoseColorStop` of the visible `Colormap::Wash` overlay
([overlay.rs:187-204](../model/overlay.rs#L187-L204)), drawn in that stop's own
colour. Rejected: an independent percentage ladder (95/80/50/30 % of max) — it
creates a second place where dose levels are defined, so the 3D shells and the
2D wash could disagree about what "the 50 % line" is. Reusing the stops means
editing a stop in the Dose pane
([dose_wash.rs:48-74](../ui/mpr_viewer/info_pane/dose_wash.rs#L48-L74)) moves
the 3D shell with it, and *Rescale palette to displayed dose* re-levels both at
once. No new level UI is needed.

Filtering: a stop is surfaced when `dose_gy > 0`, `dose_gy >= display_range.0`
(the wash's lower display threshold — below it the 2D wash is transparent, so a
3D shell there would contradict it), and the extraction actually returns
triangles (a stop above the grid maximum yields nothing and is silently
dropped, exactly like the wash showing no colour for it).

### 2. One transparency for all shells, applied as a per-frame uniform

The tooltip's slider and edit field drive a single `isodose_alpha` in
`[0.05, 1.0]`, default **0.35**. Rejected: per-level alpha — it turns a
two-widget tooltip into a table and adds per-level state to persist, for a
control nobody asked for.

**The alpha must not go through the mesh-upload path.** Materials are baked
into per-mesh GPU uniform buffers at upload time and keyed on
`generation` ([gpu.rs:456-521](../ui/mpr_viewer/three_d/gpu.rs#L456-L521)), so
folding alpha into `upload_signature` would rebuild *every* vertex/index buffer
in the scene — skin and bone included, millions of vertices — on each slider
tick. Instead the alpha rides in the camera uniform (rewritten every frame
anyway via `queue.write_buffer`) and the fragment shader applies it to meshes
flagged as isodose. Dragging the slider then costs one 80-byte buffer write.

### 3. The checkbox is hidden when the tab has no dose

Same convention as the beam checkboxes, which appear only when
`viewer.rt_plan.is_some()`. The isodose box appears only when
`viewer.overlays` holds a **visible** `Colormap::Wash` layer.

*Out of scope:* dose-primary tabs (`load_dose_as_primary`,
[dose_worker.rs:75](../app/dose_worker.rs#L75)), where the dose grid *is* the
primary volume and no wash overlay exists. There the existing Otsu arm
([iso.rs](../ui/mpr_viewer/three_d/iso.rs)) already meshes the dose cloud's
envelope, and there are no colour stops to take levels from. The checkbox stays
hidden; a later plan can add levels there if it turns out to be wanted.

---

## Geometry: no new frame, no new mesher

Two facts make this cheap and keep it clear of the two-coordinate-frames trap
(CLAUDE.md, *Two coordinate frames*):

- **The dose grid is already in absolute patient LPS.** `overlay.volume.origin`
  is the dose `ImagePositionPatient` and `overlay.iop` its orientation — that is
  exactly what the 2D compositor maps through
  ([dose.rs:81-145](../ui/mpr_viewer/slice_extraction/dose.rs#L81-L145)). The
  skin/bone meshes are in the same absolute frame. So the isodose mesh needs
  **no origin shift at all** — unlike RT structures, whose vertices are stored
  relative to the CT origin and get shifted back in
  `collect_structure_uploads` ([three_d_pane.rs:820-849](../ui/mpr_viewer/info_pane/three_d_pane.rs#L820-L849)).

- **The mesher already takes a threshold.** `extract_iso_mesh(data, dims,
  spacing, origin, iop, threshold)`
  ([mesher.rs:161-167](../ui/mpr_viewer/three_d/mesher.rs#L161-L167)) is the
  marching-tetrahedra extractor the CT arm calls twice, at −300 HU and +250 HU.
  Calling it once per dose level, with the dose grid's own `origin`/`iop`, is
  the whole geometric content of this feature. `SurfaceMesh` is the same type
  the GPU path already uploads.

---

## Implementation

### A. `three_d/isodose.rs` (new, ~180 lines + tests)

```rust
pub(super) struct IsodoseShell {
    pub(super) level_gy: f32,
    pub(super) mesh: SurfaceMesh,
}

pub(super) struct IsodoseBuildResult {
    pub(super) shells: Vec<IsodoseShell>,   // ascending by level_gy
    pub(super) signature: u64,              // geometry signature it was built for
}

pub(in crate::ui::mpr_viewer) fn spawn_isodose_build(
    dose: Arc<ImageVolume>,
    iop: [f32; 6],
    levels_gy: Vec<f32>,
    blur_passes: u32,
    signature: u64,
) -> mpsc::Receiver<IsodoseBuildResult>
```

Mirrors `spawn_iso_build` ([iso.rs:63-83](../ui/mpr_viewer/three_d/iso.rs#L63-L83)):
`rayon::spawn`, result over an `mpsc` channel, drained on the UI thread. Never
blocks the UI thread.

Body, in order:

1. Downsample-to-budget and re-pack into a flat row-major `[k*sx*sy + j*sx + i]`
   buffer — the same loop as
   [iso.rs:85-125](../ui/mpr_viewer/three_d/iso.rs#L85-L125). Budget
   `MAX_ISODOSE_VOXELS = 3_000_000` (half the iso budget: this grid is meshed
   once per level, not twice). Dose grids are usually 2–3 mm and well under it.
2. `blur_passes` iterations of `box_blur_3d` — the *Settings → 3D surface
   smoothing* value, so dose shells smooth with the same knob as skin/bone.
3. One `extract_iso_mesh(..., level)` per level, **sequentially** (each call is
   internally rayon-parallel over z-slabs, so nesting a `par_iter` over levels
   would only fight for the pool). Drop levels that return `None` or an empty
   index buffer, `info!`-log the surviving level/triangle counts.
4. Return shells sorted ascending by `level_gy`.

Levels are capped at 12 to bound the worst case; the default palette has ~6.

**No colour in the build result.** The colour is looked up from the current
stops at upload time (§C), so recolouring a stop never triggers a re-mesh.

Unit tests (machine-independent, no fixture files — CLAUDE.md workflow rule):

- `nested_levels_are_nested`: a synthetic Gaussian dose blob on a 40³ grid,
  shells at 20 % and 60 % of the peak; assert both non-empty and that the
  60 % AABB is strictly inside the 20 % AABB.
- `level_above_maximum_is_dropped`: a level above the grid max yields no shell,
  and the surviving shells keep their ascending order.
- `shell_sits_at_the_requested_isolevel`: for a linear ramp volume, every shell
  vertex's exact dose is within one voxel of the requested level — the check
  that catches an origin/spacing/iop mix-up.

### B. `three_d/mod.rs` — `ThreeDState`

```rust
pub(super) isodose: Vec<IsodoseShell>,
pub(super) isodose_pending: Option<mpsc::Receiver<IsodoseBuildResult>>,
/// Geometry signature the cached shells were built for: dose grid identity
/// (Arc pointer, dims, origin, spacing) + the level list. Colours are NOT in
/// it — see §C.
pub(super) isodose_signature: u64,
```

`invalidate()` clears all three (new image volume ⇒ new tab content).

### C. `three_d/gpu.rs` + `shaders.rs` — draw and shade

- `MeshUpload` gains `isodose: Vec<(SurfaceMesh, Color32)>` (ascending by
  level; colour resolved from the stops at collect time).
- `GpuMeshes` gains `isodose: Vec<GpuMesh>`. Material:
  `base_color = [r, g, b, 1.0]`, `params = [0.22, 0.85, 0.0, 1.0]` — the
  **`params.w = 1.0` flag** marks "scale my alpha by the global isodose alpha".
  Every existing material keeps `params.w = 0.0`, so nothing else changes
  appearance.
- `CameraUniform` gains `extra: [f32; 4]`, `.x = isodose_alpha` (the struct is
  already 16-byte aligned; `.yzw` stay reserved). `ThreeDPaintCallback` carries
  `isodose_alpha: f32` and writes it each frame — no re-upload.
- `MESH_WGSL` fragment shader, one line at the return:

  ```wgsl
  var a = material.base_color.a;
  if (material.params.w > 0.5) { a = a * camera.extra.x; }
  return vec4<f32>(color, a);
  ```

- **Draw order** in the offscreen pass
  ([gpu.rs:628-654](../ui/mpr_viewer/three_d/gpu.rs#L628-L654)): opaque bone →
  blend pipeline: structures → isodose (ascending level, so hotter shells paint
  over cooler ones) → skin last. The blend pipeline has `depth_write_enabled:
  false` and depth-tests only, so paint order *is* layer order for transparent
  geometry; nested shells therefore contribute two blended layers each (front
  and back face), which is the same behaviour the translucent skin already has
  and reads as a glow rather than an error. At the 0.35 default a 5-shell set
  stays legible with the hot spot visible through it.

### D. `info_pane/three_d_pane.rs` — the control and the plumbing

`show_threed_meta_controls`, after the skin box, guarded on a visible Wash
overlay. Snapshot + deferred-changes, per the egui convention in CLAUDE.md:

```rust
let mut show = viewer.show_isodose_surfaces;
let mut pct = viewer.isodose_alpha * 100.0;
let resp = ui.checkbox(&mut show, "Show isodose surfaces");
resp.on_hover_ui(|ui| {
    ui.label(RichText::new("Isodose surface transparency").small());
    ui.horizontal(|ui| {
        ui.add(egui::Slider::new(&mut pct, 5.0..=100.0).show_value(false));
        ui.add(egui::DragValue::new(&mut pct).speed(1.0).range(5.0..=100.0).suffix(" %"));
    });
    ui.label(RichText::new(format!("{n} levels from the dose wash")).small().color(TEXT_SECONDARY));
});
viewer.show_isodose_surfaces = show;
viewer.isodose_alpha = (pct / 100.0).clamp(0.05, 1.0);
```

The tooltip stays open while the pointer travels into it: egui 0.35's
`should_show_tooltip(response, /* allow_interactive_tooltip */ true)`
(`egui/src/containers/tooltip.rs:252-275`) keeps a tooltip alive when it
contains interactive widgets — a `Slider` and a `DragValue` qualify. Both
widgets edit the same `pct`, so they track each other live.

In `render_three_d`:

1. **Drain** `isodose_pending` exactly like the iso build
   ([three_d_pane.rs:39-82](../ui/mpr_viewer/info_pane/three_d_pane.rs#L39-L82)),
   accepting the result only when its `signature` still matches.
2. **Spawn** when `show_isodose_surfaces` is on, a visible Wash overlay exists,
   and the current geometry signature differs from `isodose_signature`. The
   signature is a hash of the dose `Arc` pointer, dims, origin, spacing, and the
   level list — so a new dose selection, a moved stop, or a changed display
   floor rebuilds automatically and no explicit invalidation has to be
   sprinkled through `set_dose_overlay` and the dose-selection apply path.
   Building only while the checkbox is on keeps the cost off users who never
   ask for it.
3. **Collect** `(mesh, colour)` pairs by matching each cached shell's
   `level_gy` back to the nearest current stop, and fold into
   `upload_signature` ([three_d_pane.rs:212-221](../ui/mpr_viewer/info_pane/three_d_pane.rs#L212-L221)):
   `^ ((show_isodose_surfaces as u64) << 2) ^ (isodose_upload_hash << 3)`,
   where the upload hash covers shell count, triangle counts, and colours —
   **not** the alpha.
4. Pass `isodose_alpha` into `ThreeDPaintCallback`.

While a build is pending, `ui.ctx().request_repaint()` as the iso path does.

### E. State and persistence

- [mpr_viewer/mod.rs](../ui/mpr_viewer/mod.rs): `pub show_isodose_surfaces:
  bool` (default `false`) and `pub isodose_alpha: f32` (default `0.35`), doc
  comments in the style of the neighbouring `show_skin_surface`.
- [workspace_state.rs:125-200](../ui/mpr_viewer/workspace_state.rs#L125-L200)
  and [workspace/mod.rs:230-250](../workspace/mod.rs#L230-L250): save/restore
  both, each `#[serde(default)]` so existing workspace files still load. Note
  `isodose_alpha`'s `#[serde(default)]` would give `0.0` (invisible) for old
  files, so it needs an explicit `default_isodose_alpha() -> f32 { 0.35 }` and
  a clamp on restore.
- **No** entry in File→Settings: this is a per-viewer display toggle like the
  beam boxes, not an application default like `show_bone_surface`.

### F. Files touched

| File | Change |
|---|---|
| `three_d/isodose.rs` | **new** — build + spawn + unit tests |
| `three_d/mod.rs` | `mod isodose;` re-export, three `ThreeDState` fields, `invalidate()` |
| `three_d/gpu.rs` | `MeshUpload.isodose`, `GpuMeshes.isodose`, material flag, `CameraUniform.extra`, draw order |
| `three_d/shaders.rs` | `extra` in the `Camera` struct, two lines in `fs_main` |
| `info_pane/three_d_pane.rs` | checkbox + tooltip, drain/spawn, collect, signature, callback field |
| `mpr_viewer/mod.rs` | two viewer fields + defaults |
| `mpr_viewer/workspace_state.rs`, `workspace/mod.rs` | persistence |

Order of work: A+B (build pipeline, testable on its own) → C (render path,
verifiable by hardcoding the alpha) → D (UI) → E (persistence).

---

## Risks and what they'd look like

| Risk | Symptom | Mitigation |
|---|---|---|
| Wrong frame (origin/iop mix-up) | Shells offset from the wash, or mirrored | §Geometry: pass the dose grid's own `origin`/`iop`, **no** origin shift; `shell_sits_at_the_requested_isolevel` test pins it |
| Alpha in the upload signature | Slider drag stutters, whole scene re-uploads | Alpha travels in the camera uniform only; explicitly excluded from both signatures |
| Big dose grid × many levels | Seconds of lag on enabling | Rayon background build (never on the UI thread), 3M-voxel budget, 12-level cap, only builds while the box is on |
| Nested transparent shells | Muddy render, hot spot invisible | Ascending draw order, 0.35 default, user-adjustable to 5 % |
| Colour edit re-meshes | Stop colour drag feels heavy | Colour resolved at upload, not at build |

---

## Verification

`cargo build`, `cargo clippy --all-targets`, `cargo test` (the new isodose tests
are synthetic and need no fixture files).

Manual GUI checklist — 3D pane of an RT bundle tab with an RTDOSE:

1. Open an RT bundle with dose → View → **3D**. Only the four existing
   checkboxes are present *before* the dose finishes loading; **Show isodose
   surfaces** appears once the wash is up.
2. Tick it → coloured, translucent shells appear nested inside the skin
   envelope, in the wash's own colours, with the hottest innermost.
3. Hover the checkbox → the tooltip opens; move the pointer into it → it stays
   open. Drag the slider → the shells fade smoothly, no stutter, no rebuild
   flicker. Type `10` into the field → the slider follows and the shells go
   nearly ghostly.
4. Cross-check against 2D: the shell colours and the levels they sit at match
   the Dose pane's stop table, and nothing is drawn below the wash's lower
   display threshold.
5. Dose pane → move a stop's Gy value → the matching shell moves. Change a
   stop's colour → the shell recolours *without* a visible rebuild pause.
6. Dose pane → *Select doses…* → change the selection → shells rebuild for the
   new grid.
7. Untick → shells disappear, skin/bone/structures/beams unchanged. Orbit and
   Ctrl+scroll still behave.
8. Open a plain CT series (no dose) → the checkbox is absent.
9. Save the workspace, restart, reopen → the toggle and the transparency come
   back as set.
