# Plan 29 — Merge the BEV pane into the MLC pane (slice / DRR background)

Status: **proposed** (2026-08-08; re-validated against the tree 2026-09-03). No
code written yet.

**Revised 2026-09-03.** Every anchor in §0 and §6 was re-checked against the tree
and the design still stands: both panes are unchanged in shape, and §1's
one-argument change is still one argument. Four things have moved under it, each
marked *(2026-09-03)* where it lands.

1. Missing slices are now real blank Z slots, and they break a path integral in a
   way they never broke a single slice — §3.2 item 4.
2. The DRR formula is CT-only, and this pane can be handed an MR — §3.2 item 5.
3. The MLC pane sizes its texture to the whole window, which the BEV pane never
   did; a projection at that size costs 60× what the BEV pane costs today —
   §3.2.1.
4. §6's claim that `draw_bev_overlay` is the only place drawing the effective
   aperture is no longer true, and the outline it wanted to carry over has
   already been built, tried and removed once — §6.

Open question 2 is answerable: the model carries the SAD (§11). Line references
have been re-pinned; the file otherwise stands as written.

## 0. What exists today

Two View panes draw the same beam from the same source, and neither is complete:

| | **MLC** (`InfoPaneKind::MlcView`) | **BEV** (`InfoPaneKind::Bev`) |
|---|---|---|
| file | [mlc_pane.rs](src/ui/mpr_viewer/info_pane/mlc_pane.rs) | [bev_pane.rs](src/ui/mpr_viewer/info_pane/bev_pane.rs) |
| background | oblique CT slice **through the isocenter plane** (`render_beam_plane_slice`) | max-intensity **projection along the beam** (`render_bev_image`) |
| image frame | pre-collimation beam axes `right_beam` / `up_beam` | BLD axes `right` / `up` (collimator-rotated) |
| aperture | full leaf drawing, rotated by the collimator angle (`paint_mlc_aperture`) | opening rectangles only, **intersected across MLC layers** (`draw_bev_overlay`) |
| structures | isocenter-plane cross-sections (`beam_plane_boundary_segments`) | none |
| dose | wash reconstructed in the beam plane | none |
| extent | MLC boundaries ∪ jaws, × 1.15, ÷ `mlc_view_zoom` | volume bounding box, ÷ `bev_state.zoom` |
| windowing | fixed `bev_state.window_center/width` | right-drag adjusts them |
| room badge / overlay line | yes | no |
| maximize | yes (`pane_supports_maximize`) | no |

Both read the same [`BevState`](src/ui/mpr_viewer/types.rs#L88) and the same beam /
control-point selection, and both render on a rayon worker into a texture via
[viewer_bev.rs](src/ui/mpr_viewer/viewer_bev.rs).

*(2026-09-03)* Neither is the app's quantitative beam view any more. Plans 19, 28
and 36 have given the standalone [mlc_view.rs](src/ui/mlc_view.rs) a fluence map
and per-segment dynamics graphs, which makes the division of labour clean and
argues *for* this merge: the standalone view is where a physicist reads numbers
off a beam, and the MPR pane's one job is the aperture against the anatomy. The
merged pane need not carry every physics readout, because a view that does
already exists.

The end state of this plan: **one pane** — MLC — whose background is either the
anatomy slice (as now) or the beam projection, with the contoured structures
reconstructed for whichever background is showing, and eventually dose.

## 1. The one decision everything else follows from

The BEV renders in BLD axes and paints the aperture unrotated; the MLC pane
renders in beam axes and paints the aperture rotated by the collimator angle.
**Unify on the MLC pane's convention:** the projection moves to
`right_beam` / `up_beam`, and the aperture keeps being rotated on top.

That is one changed argument in
[`render_bev_image`](src/ui/mpr_viewer/bev.rs#L120) (`projection.right`/`up` →
`projection.right_beam`/`up_beam`) and it is the whole reason the merge is cheap:
after it, both backgrounds occupy the same square, at the same extent, in the
same millimetre frame, so the structure outlines, the leaf drawing, the jaws, the
crosshair and the hover math are shared verbatim.

It is a visible change to the old BEV picture for any beam with a non-zero
collimator angle — the anatomy no longer turns with the collimator. That is the
correct picture: the patient does not rotate when the collimator does, and it is
already what the MLC pane shows.

Consequences worth stating up front:

- **Extent.** One extent for both modes — the MLC pane's field-driven one, so
  switching background does not change scale. The DRR is then field-sized
  (≈ ±115 mm) rather than volume-sized. `ZOOM_MIN = 0.5`
  ([zoom.rs](src/ui/zoom.rs#L11)) gives 2× the field at most zoomed out, which
  covers a normal thorax but not a whole patient. **Deferred, not solved:** if
  the first GUI pass wants the whole patient, add a "Field / Volume" extent
  source to the meta controls (`bev::beam_extent_mm` already computes the
  volume-driven one). Do not lower `ZOOM_MIN`; it is shared with the MPR
  viewports.
- **Windowing.** The slice wants a CT window (40/400); a path integral does not —
  see §3.3. Two window states, one gesture (right-drag, adopted from the BEV
  pane, which is the only place it exists today).
- **`bev_state.zoom`, `base_extent_mm`, `extent_mm`, `tex`, `pending`,
  `requested_size_px`** exist only for the BEV pane and die with it (§6).

## 2. Module layout

[bev.rs](src/ui/mpr_viewer/bev.rs) is 670 lines, roughly half of it the beam-frame
unit tests. Adding a DRR accumulator, a dose projection and a silhouette
rasteriser pushes it past 1200. Split it first, as a pure move:

```
src/ui/mpr_viewer/bev/
  mod.rs         — re-exports; BevProjection; compute_bev_projection,
                   beam_reference_isocenter, beam_extent_mm
  frame.rs       — beam_direction, beam_frame_axes, rotate_about_axis,
                   volume_center/corners, patient_to_voxel, sample_trilinear
                   + the existing #[cfg(test)] mod tests (moved unchanged)
  render.rs      — render_beam_plane_slice, render_beam_projection
  silhouette.rs  — §4
```

Keep the `bev` name and `BevState`: "beam's-eye view" is still exactly what this
is, and renaming touches [workspace_state.rs](src/ui/mpr_viewer/workspace_state.rs),
[workspace/mod.rs](src/workspace/mod.rs) and every call site for no gain.

## 3. Phase 1 — background mode

### 3.1 State

In [types.rs](src/ui/mpr_viewer/types.rs):

```rust
/// What the MLC pane draws behind the aperture.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum BeamBackground {
    /// Oblique CT slice through the isocenter plane — the anatomy actually at
    /// the isocenter, not what the beam passes through.
    #[default]
    Slice,
    /// Digitally reconstructed radiograph: attenuation summed along the beam.
    Drr,
    /// Maximum HU along the beam. Optional third mode — same loop, different
    /// accumulator, and it is what the retired BEV pane showed.
    Mip,
}
```

`BevState` gains `beam_background: BeamBackground` and `beam_plane_mode_rendered:
BeamBackground` (what is actually baked into the texture, so a mode switch marks
`beam_plane_dirty`). `reset()` returns it to `Slice`.

The texture slot is shared: one `beam_plane_tex`, one `beam_plane_pending`, one
`beam_plane_dirty`. Nothing gains a second texture.

### 3.2 Renderer

`render_beam_projection(vol, iop, beam, cp, patient_position, size_px, extent_mm,
mode, window, dose) -> egui::ColorImage` — same shape as
`render_beam_plane_slice`, so `ensure_beam_plane_texture` dispatches on the mode
and everything downstream is unchanged.

The pixel loop is today's `render_bev_image` with five changes:

1. plane axes `right_beam` / `up_beam` (§1);
2. sampling step derived from the volume instead of a fixed 96 samples:
   `step_mm = min(dz, dy, dx).max(0.5)`, sample count clamped to `96..=512` so a
   thin-slice CT cannot make one repaint take a second. The clamp is on the
   *count*: past 512 the step stretches, the loop does not grow;
3. the accumulator is per-mode:
   - `Mip` — `best = best.max(hu_normalised)`, i.e. today's behaviour.
   - `Drr` — water-equivalent path length. `mu = ((hu + 1000) / 1000).max(0.0)`
     (HU → relative electron density, air ⇒ 0, water ⇒ 1), `acc += mu * step_mm`.
     Result is in mm of water; a thorax gives a few hundred. Air outside the
     volume contributes nothing, so a partly-covered ray is not penalised —
     which is what makes the shoulders of the image look right.

     This is a first-order DRR: no beam hardening, no spectrum, no inverse-square
     falloff, and a parallel projection rather than a divergent one from the
     source — though see §11 open question 2, where the SAD turns out to be
     available. It is a *registration-grade* picture, not a dosimetric one, and
     §3.4 says so on screen.
4. **Blank slices must not be integrated.** *(2026-09-03 — new since this plan was
   written; commit `2cc5e71`.)* A series with missing instances now reconstructs
   onto the lattice its present slices actually lie on and leaves the gaps blank
   ([`ImageVolume::slice_source`](src/model/image_volume.rs#L40)); a blank slot is
   filled by [`gap_fill_value`](src/model/image_volume.rs#L320) — −1000 for CT,
   but **0.0, i.e. water, for every other modality**.

   In slice mode a gap costs one slice out of a stack the user is scrolling
   through, and it looks like what it is. A path integral crosses the gap on
   *every ray that enters it*, so the same gap becomes a band across the image:
   dark on CT, where the ray integrates through air that is really tissue, and
   bright on anything else, where the fill reads as water. `Copied` slices are
   wrong in the other direction — they double-count the neighbour whose place
   they hold.

   So the projection reads `vol.slice_source`, accumulates only from slots that
   are `SliceOrigin::Instance`, and scales the result by the ratio of the ray's
   in-volume path length to the length it actually sampled. A ray crossing a gap
   is then scaled up to what the missing tissue would have contributed, rather
   than darkened by its absence. Outside the volume is untouched by this — that is
   genuinely air, and a partly-covered ray is still not penalised. The distinction
   the code has to keep is that a gap is *unknown tissue*, not known vacuum.
   `Mip` skips the same slots for the opposite reason: a −1000 never wins a max,
   but a non-CT 0.0 fill would.
5. **DRR is CT-only.** *(2026-09-03.)* `mu = (hu + 1000) / 1000` is an identity
   about Hounsfield units, and `ImageVolume::modality` says whether it applies. An
   RT plan can be authored on an MR (MR-only planning, MR-linac), and this pane is
   then handed an MR volume on which the formula yields a plausible-looking and
   meaningless picture — the worst failure mode a viewer has. Gate it: the **DRR**
   button is disabled for a non-CT volume, with a tooltip saying why, and
   `beam_background` falls back to `Slice` when a workspace restores `Drr` onto
   one. `Slice` and `Mip` stay offered for every modality — both are windowed
   intensities, which are defined whatever the values mean.

### 3.2.1 Resolution *(2026-09-03)*

The BEV pane clamps its texture to `avail.min().clamp(64.0, 420.0)`
([bev_pane.rs:159](src/ui/mpr_viewer/info_pane/bev_pane.rs#L159)). The MLC pane
does not — it renders at `max_side` px, the whole window when the pane is
maximized
([mlc_pane.rs:196-204](src/ui/mpr_viewer/info_pane/mlc_pane.rs#L196-L204)). That
is free today, because a slice is one trilinear sample per pixel. A projection is
not:

| | pixels | samples/px | trilinear samples |
|---|---|---|---|
| BEV pane today (420 px cap, 96 samples) | 176 k | 96 | 17 M |
| merged DRR, maximized (1400 px, 512 samples) | 1.96 M | 512 | 1 000 M |

— per repaint, and it repaints on every control-point step, which is what
scrolling a VMAT arc is. So the projection gets its own side cap (512 px) and is
drawn upscaled into the same rect: it is a smooth image, and bilinear upscale is
invisible on it where it would visibly blur the slice.
`ensure_beam_plane_texture` therefore clamps the requested side *by mode*, and
`beam_plane_size_px` records the clamped value, so switching mode re-renders at
the right size instead of reusing the other mode's.

### 3.3 DRR windowing

CT window/level is meaningless on a path integral, so `BevState` gains
`drr_window: Option<(f64, f64)>` (center, width in mm-water), `None` = not yet
derived. On the first render of a beam the worker returns the 1st/99th percentile
of the accumulated values alongside the image (`BevRenderMsg` grows two `f32`s),
and the viewer seeds `drr_window` from them. Right-drag adjusts it exactly as
`adjust_bev_windowing` adjusts the CT window today — which of the two the gesture
edits is decided by `beam_background`. Changing the active beam clears
`drr_window` back to `None`; stepping control points does not.

### 3.4 UI

In `show_meta_info_section` ([info_pane/mod.rs](src/ui/mpr_viewer/info_pane/mod.rs#L319)),
under the existing MLC beam selector, a three-way segmented control
(`selectable_label`s in a `horizontal`, same idiom as the meta-pane toggles):

```
Background   [ Slice ] [ DRR ] [ MIP ]
```

Setting it writes `beam_background` and sets `beam_plane_dirty`. Nothing else in
the pane changes shape — the aperture, room badge, overlay line, tooltip, scroll
and zoom handling are mode-independent.

The overlay line ([mlc_pane.rs](src/ui/mpr_viewer/info_pane/mlc_pane.rs#L307))
gains the mode and, for DRR, what it is a projection of:

```
CP 12/166 | G:34.0° C:45.0° T:0.0° | HFS | DRR (Σ attenuation, ±184 mm) | X1+X2 · 2 stacked MLC layers
```

*(2026-09-03)* The DRR's unit is mm of water, and the count of blank slices
appears when it is non-zero. The projection is the one view in which a gap
changes a whole band of the image rather than one slice of a stack, so it has to
be named where the picture is:

```
… | DRR (Σ attenuation, ±184 mm, 3 slices missing) | …
```

## 4. Phase 2 — structures in the projection

In slice mode a structure is a cross-section: `intersect_mesh_with_oblique_plane`
against the isocenter plane. In projection mode it must be the **silhouette** —
the outline of the structure's shadow along the beam — or it says nothing about
what the aperture covers.

### 4.1 How to compute it

Recommended: **ray-cast coverage, then trace.** For each cell of an N×N grid
spanning the same `extent_mm` square, cast a ray along `beam_dir` and ask whether
it hits the mesh at all; then run marching squares over the resulting coverage
bitmap to get closed polylines in beam (u, v) mm.

The ray half already exists: [`point_in_mesh`](src/ui/mpr_viewer/structure_mesh/query.rs#L138)
is a BVH walk with `moller_trumbore` per triangle, counting crossings along +x.
Generalise it to `mesh_ray_span(mesh, origin, dir) -> Option<(f32, f32)>`
returning the first and last hit distances; `point_in_mesh` keeps its parity
logic on top of the same traversal. The span is free and pays for itself twice —
it is the coverage test *and* the depth information phase 3 wants.

**Two things do not generalise, and both fail silently** *(2026-09-03)*.
`point_in_mesh` early-returns `false` for a point outside the mesh AABB
([query.rs:143-149](src/ui/mpr_viewer/structure_mesh/query.rs#L143-L149)), and a
silhouette ray *starts* far outside the AABB by construction — on the isocenter
plane at −`depth_half_mm`. Kept, that early-out reports every structure as missing
the field, which on screen is indistinguishable from "meshes not built yet". And
the traversal keeps only crossing *parity*, never the distances, while the span
wants `min`/`max` over every `t > 0`. Both belong to the span function rather than
to `point_in_mesh`, which keeps its early-out: factor out the BVH walk and let the
two callers do their own accumulation.

Alternatives considered and rejected:

- **Silhouette edges** (edges whose two adjacent triangles face opposite ways).
  Exact and cheap, but needs edge adjacency the mesh does not store, and on a
  marching-tetrahedra surface it produces many short disconnected chains that
  draw as fuzz. Rejected.
- **Project triangles and rasterise with non-zero winding.** Faster than ray
  casting for large meshes, but needs a triangle rasteriser written from scratch
  and gives no depth. Keep as the fallback if §4.3 measures too slow.
- **Union of M plane cross-sections along the beam.** Reuses the existing slicer
  with no new geometry code, but the union of outlines is not the silhouette
  outline — internal edges survive — so it needs the same rasterise-and-trace
  tail anyway. Rejected.

### 4.2 Where it lives, and the index invariant

New `bev/silhouette.rs`:

```rust
pub(super) struct BeamSilhouettes {
    pub(super) key: SilhouetteKey,
    /// Parallel to `MprViewer::structures` — index i is identity, exactly as
    /// `StructureMaskCache::per_structure` is. `None` = mesh not built yet, or
    /// the structure misses the field entirely.
    pub(super) per_structure: Vec<Option<Vec<Vec<[f32; 2]>>>>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct SilhouetteKey {
    beam: usize,
    control_point: usize,
    extent_mm: f32,      // compared with a 0.5 mm tolerance, as the texture is
    grid_px: usize,
    mask_generation: u64, // MprViewer::structure_build_generation
    meshes_ready: usize,  // count of Some(_) in structure_masks.per_structure
}
```

`mask_generation` + `meshes_ready` is what makes the cache correct while the
structure meshes are still arriving: each `RoiReady` bumps `meshes_ready` and
invalidates. **The `Vec` is never filtered or reordered** — a structure with no
mesh yet gets `None` and is skipped at draw time, which is what slice mode
already does.

Computed on a rayon worker, delivered over `mpsc`, cached on `BevState` — the
same pattern as `beam_plane_pending`, with the stale outlines staying on screen
while the new ones compute. Visibility and colour are applied at *draw* time, so
toggling a ROI is instant and does not re-run anything.

### 4.3 Cost

N = 256, twelve structures ⇒ ~790 k BVH ray casts per control point. Each is a
handful of node tests plus a few triangle intersections; on rayon this should
land in the tens of milliseconds, but it is the number to measure before the
grid size is fixed. Mitigations, in order: cull by projecting the mesh AABB into
(u, v) first and only rasterising cells inside it (cheap, big win for small
ROIs); drop to N = 192; then the triangle rasteriser of §4.1.

### 4.4 Drawing

Same `to_screen` and same `Stroke::new(1.5, structure.color)` as slice mode, so
the two backgrounds read as one pane. To keep "outline of a shadow" from being
mistaken for "outline of a cross-section", draw the silhouette at ~70 % alpha
with a 2.0 px stroke. The overlay line already names the mode, so nothing else is
needed.

## 5. Phase 3 — dose in the projection

Next step, after §3 and §4 have been through a GUI pass.

The projection worker already walks every ray; sampling the dose grid on the same
walk costs one more interpolation per step. Two products, both useful:

- **Projected dose wash** — `max` along the ray (the dose the beam line passes
  through at its worst), colour-mapped through the overlay's existing
  `dose_stops` / `display_range` / `colormap` and blended over the DRR grey.
  Reuses [`composite_dose_wash_pixel`](src/ui/mpr_viewer/slice_extraction/dose.rs#L151)
  after splitting its "dose value → colour" tail out of its "patient mm → dose
  value" head, so slice mode and projection mode share the colour mapping and
  cannot drift.
- **Projected isodose lines** — marching squares over the projected dose map at
  the same stops, drawn as lines like the structures. Legible on top of a DRR in
  a way a wash is not, and it reuses the §4.2 tracer.

State: one more `BevState` field for the projection mode (`Max` / `Mean` / off),
folded into the existing `beam_plane_dose_sig` so a dose change re-renders.

**Fix `beam_plane_dose_sig` while you are in there** *(2026-09-03)*. As written
([viewer_bev.rs:201](src/ui/mpr_viewer/viewer_bev.rs#L201)) it hashes the dose
volume pointer, the alpha, the display range and `dose_stops.len()` — not the
colormap, and not the stop *values*. Changing the colormap or editing a stop
therefore leaves the beam-plane texture stale today, in slice mode, already. It is
a two-line fix, and this plan is the first thing that would depend on it.

**Say what it is.** A dose projection is not a delivered dose and not a DVH
input; the overlay line must read `Dose: max along beam`, never a bare `Dose`.
Mean-along-ray is the honest second option (it is a path average, i.e. what a
portal image would integrate) and is one line more.

## 6. Phase 4 — retire the BEV pane

Only after §3 and §4 ship and the user has walked §9 once.

Deletions:

- [bev_pane.rs](src/ui/mpr_viewer/info_pane/bev_pane.rs) — `render_bev_dummy`,
  `show_bev_meta_controls`, and their entries in `INFO_PANES`,
  `show_meta_info_section`, and the "manages its own input" list in
  `show_info_content`.
- `InfoPaneKind::Bev` and its two `match` arms in
  [workspace_state.rs](src/ui/mpr_viewer/workspace_state.rs#L27) — see below.
- `MprViewer::{ensure_bev_texture, zoom_bev, adjust_bev_windowing → renamed}` and
  `BevState::{tex, pending, dirty, requested_size_px, base_extent_mm, extent_mm,
  zoom}` in [viewer_bev.rs](src/ui/mpr_viewer/viewer_bev.rs) /
  [types.rs](src/ui/mpr_viewer/types.rs). `invalidate()` loses its first line.
- The `InfoPaneKind::Bev` arm of the Ctrl+scroll guard at
  [mod.rs:732](src/ui/mpr_viewer/mod.rs#L732).
- The default `active_info_pane: InfoPaneKind::Bev`
  ([mod.rs:400](src/ui/mpr_viewer/mod.rs#L400)) becomes `MlcView`;
  `ensure_active_info_pane` already falls back to the first visible View pane for
  a tab with no plan, so a non-RT tab is unaffected.

**The effective aperture — revised 2026-09-03.** This plan said `draw_bev_overlay`
was the *only* place in the app drawing the **effective aperture**, and that
deleting the pane would therefore make plan-28 §7.2's requirement unmet
everywhere. Neither half survives a look at the tree.

- The fluence layer draws the same intersection from the same `mlc.strips()` /
  `mlc.opening()` pair ([mlc_fluence.rs](src/ui/mlc_fluence.rs)), including a
  single-segment mode for the selected control point and a **Combined (as
  delivered)** / per-layer selector
  ([mlc_fluence.rs:574-594](src/ui/mlc_fluence.rs#L574-L594)). The intersection is
  reachable in the UI without this pane.
- The drawing itself has already been ruled on. Plan-28 §7.2 proposed the outline,
  it was built, and it was taken back out:
  [mlc_view.rs:1650](src/ui/mlc_view.rs#L1650) — *"No effective-aperture outline is
  drawn here. It was tried and read as a second set of boxes over the leaves
  rather than as the aperture."* The `MlcDraw::show_effective` that
  [mlc_view.rs:63](src/ui/mlc_view.rs#L63) still documents no longer exists.

So the carry-over drops from a requirement to an option, and it is **not** part of
the first cut of phase 6: delete `draw_bev_overlay` with the pane. If the GUI pass
on §9 item 10 finds the fluence map is not close enough — it is an intensity map
in another view, not a crisp outline over *this* anatomy — add the overlay back
afterwards as a default-off checkbox beside the background selector:

```
Background   [ Slice ] [ DRR ] [ MIP ]
             ☐ Effective aperture      ← only if the GUI pass asks for it
```

with the fill and stroke it uses today (`(180,140,0)` at α 32 / solid 1.0) and
drawn *rotated by the collimator angle* like everything else in this pane — the one
change it needs, since it currently assumes BLD-aligned screen axes. Restore
`MlcDraw::show_effective` rather than duplicating the geometry a third time.
Either way, [mlc_view.rs:63](src/ui/mlc_view.rs#L63)'s doc comment is stale and
should be fixed by whichever phase gets there first.

Workspace compatibility ([workspace/mod.rs](src/workspace/mod.rs#L268)):

- `info_pane_from_str("bev")` must map to `InfoPaneKind::MlcView` **and** set
  `beam_background = Drr`, so a saved BEV workspace reopens as the thing it was.
  Keep the string accepted forever; it costs one match arm.
- `BevCamera` keeps `extent_mm` / `zoom` as ignored `#[serde(default)]` fields
  (old files carry them; new files write zeros) and gains
  `beam_background: Option<String>` and `drr_window: Option<(f64, f64)>`.

## 7. Invariants this plan touches

- **Structure index `i` is identity.** `BeamSilhouettes::per_structure` is a new
  side-array parallel to `structures`. Never filtered, never sorted; missing
  entries are `None`.
- **MLC layer index `l` is identity.** Untouched — the leaf drawing keeps going
  through `paint_mlc_aperture` with `uniform_layer_color: true`. Should §6's
  optional effective-aperture overlay come back, it is the *intersection* of the
  layers (`strips` / `opening`), never their union, and the checkbox label must
  say "effective".
- **A volume's Z index is not a frame index.** *(2026-09-03.)* The projection is
  the first thing in this app that integrates *along* the slice axis, and so the
  first for which a blank slot is more than a cosmetic gap. §3.2 item 4 is the
  rule: only `SliceOrigin::Instance` may contribute, and the accumulated value is
  normalised by the path actually sampled.
- **Two coordinate frames.** The projection samples in **patient mm** (like
  `render_beam_plane_slice`), while `beam_plane_boundary_segments` and the new
  silhouettes take **origin-relative** coordinates — which is why
  [mlc_pane.rs:149-157](src/ui/mpr_viewer/info_pane/mlc_pane.rs#L149) subtracts
  `vol.origin` before slicing. The silhouette worker must do the same shift,
  exactly once. This is the likeliest bug in the whole plan.

## 8. Tests (machine-independent, no fixtures)

New unit tests, in `bev/frame.rs`, `bev/render.rs` and `bev/silhouette.rs`:

1. **The projection is collimator-independent.** Render a synthetic volume at
   collimator 0° and 45°, same beam otherwise; the images must be identical. This
   is §1's claim, and it fails on today's code.
2. **DRR of a water box** of known thickness returns an accumulated value equal
   to that thickness ± one step, for a gantry-0 and a gantry-90 beam.
3. **MIP still equals the old behaviour** for a single bright voxel: peak value
   at the pixel the voxel projects to, for a couple of gantry angles.
4. **Silhouette of a sphere mesh** (built from analytic contours through the
   existing `build_structure_mesh`) is a single closed loop whose radius is the
   sphere's ± one grid cell, at several gantry/couch pairs — the silhouette of a
   sphere is the one shape that is the same from every direction, which is what
   makes it the right test subject.
5. **Silhouette of an off-isocenter structure** that the isocenter plane misses
   entirely is non-empty — the case that distinguishes a silhouette from a
   cross-section, and the reason this feature exists.
6. **`mesh_ray_span` agrees with `point_in_mesh`**: a point strictly inside the
   returned span is inside the mesh, one outside it is not, sampled over a mesh
   and a set of rays.
7. **A blank slice does not band the DRR** *(2026-09-03)*. A water box with one Z
   slot forced to `SliceOrigin::Blank` and filled with the CT gap value
   accumulates the same thickness, within one step, as the same box with no gap.
   The un-normalised version fails it by exactly one slice thickness, which is
   what makes it worth writing.
8. **`mesh_ray_span` finds a mesh from outside its AABB** *(2026-09-03)*: a ray
   starting well outside the bounding box and aimed through the mesh returns a
   span. This is §4.1's silent failure, and the only test that catches it.

Existing `bev.rs` tests move unchanged into `bev/frame.rs` and must stay green —
they pin the beam frame and patient positions, which this plan does not touch.

## 9. GUI checklist (user-walked)

Open an RT plan bundle with structures, a CT and a dose, on a VMAT beam:

1. MLC pane, **Slice**: unchanged from today — anatomy at the isocenter plane,
   structure cross-sections, leaves rotated by the collimator, room badge,
   overlay line.
2. Switch to **DRR**: same scale, same aperture position, anatomy now a
   projection. Bones read as bright; the field edge is where it was in slice
   mode.
3. Scroll through control points in DRR mode: the projection follows the gantry,
   the aperture follows the leaves, neither jumps or flips. Watch a couch-kicked
   control point in particular.
4. A beam with collimator ≠ 0: the anatomy does **not** turn with the collimator;
   the leaves do.
5. Structures in DRR mode are shadows, not cross-sections — a ROI wholly above or
   below the isocenter plane, invisible in slice mode, is drawn.
6. Toggle a ROI's visibility: instant, no re-render pause.
7. Ctrl+scroll zoom and right-drag windowing work in both modes; the DRR keeps
   its own contrast when you switch back and forth.
8. Maximize the pane; both modes fill it without letterboxing.
9. **MIP** mode looks like the retired BEV pane did (modulo the collimator
   rotation of item 4).
10. Dual-layer plan, the effective aperture: open the same beam and control point
    in the standalone MLC view's fluence map and judge whether it answers "what
    actually gets through" well enough. If it does, §6's checkbox is not needed and
    the retired overlay stays retired. If it does not, the checkbox comes back and
    is checked here instead: the shaded openings are the *intersection* of the
    layers, and they sit inside the drawn leaf tips of both.
11. Save a workspace in each mode, reopen: same pane, same mode, same contrast.
    Then open a workspace saved *before* this change with the BEV pane active —
    it must open the MLC pane in DRR mode.
12. A series with **missing instances** (the log carries "Slice stack is missing N
    instance(s)"): the DRR shows no dark or bright band where the gap is, and the
    overlay line names the count. Compare a lateral beam — gantry 90, whose rays
    run along the gap — against an AP one, since only the first can show the band.
13. An RT plan on a **non-CT** series: the **DRR** button is disabled and its
    tooltip says why; **Slice** and **MIP** both work.

## 10. Sequencing

| | scope | ships |
|---|---|---|
| 2 | `bev.rs` → `bev/` module split, pure move | with phase 1 |
| 3 | background mode + DRR/MIP renderer + DRR windowing + selector + resolution clamp + blank-slice handling | **first PR** |
| 4 | `mesh_ray_span`, silhouette worker + cache + drawing | second PR |
| 6 | retire the BEV pane, workspace compat (effective aperture only if §9 item 10 asks for it) | third PR, after a GUI pass |
| 5 | dose in the projection (wash, then isodose lines) | fourth PR |

Phase 6 deliberately comes *after* the GUI pass on 3 and 4: as long as the BEV
pane still exists, the merged pane can be compared against it side by side, which
is how items 2, 4 and 9 of §9 get judged.

**Documentation** *(2026-09-03 — the plan had none, and this repo keeps `doc/`
current).* Phase 3 rewrites the MLC pane's section of
[doc/mpr_viewer.md](doc/mpr_viewer.md) for the background modes and their units.
Phase 6 deletes the **BEV Pane** section at
[doc/mpr_viewer.md:233](doc/mpr_viewer.md#L233) and drops the name from the
View-pane lists at [doc/mpr_viewer.md:25](doc/mpr_viewer.md#L25) and
[doc/mpr_viewer.md:161](doc/mpr_viewer.md#L161),
[doc/index.md:43](doc/index.md#L43) and [doc/viewers.md:3](doc/viewers.md#L3).

## 11. Open questions

1. **Field-sized vs volume-sized DRR** (§1). Deferred to the first GUI pass; the
   fix, if wanted, is a "Field / Volume" extent toggle, not a lower zoom floor.
2. **Divergent vs parallel projection.** *(2026-09-03 — the blocker is gone.)* A
   real DRR diverges from the source (SAD ≈ 1000 mm), which magnifies anatomy off
   the isocenter plane by up to a few percent and is what makes a DRR match a
   portal image. This was flagged as conditional on "if the plan carries an SAD".
   It does: [`RtPlanBeam::source_axis_distance_mm`](src/model/rt_plan.rs#L124),
   an `Option<f32>` read from (300A,00B4). So it is decidable inside phase 3
   rather than deferred past it — ray origins move from
   `plane_point − depth·beam_dir` to the source point, and each ray runs from the
   source through its own pixel. Parallel stays the fallback for a beam that
   carries no SAD, and stays the reference the §8 tests are written against, since
   a divergent ray no longer integrates a constant thickness through a box. The
   aperture drawing is already at-isocenter, so a divergent background is *more*
   correct against it, not less.
3. **Keep MIP at all?** It is three lines and it is what users of the BEV pane
   have been looking at, so keeping it makes phase 6 a non-event. Drop it later
   if nobody selects it.
