# Plan 25 — Patient orientation figure in the MPR viewports

Status: **implemented** (2026-08-03; awaiting manual GUI verification).

Visual proposals + a working prototype of the proposed renderer (the geometry and
projection below, in JS on a canvas):
<https://claude.ai/code/artifact/cfc34333-1616-471c-b997-f1bf1f22345e>

## Context

Orientation is conveyed today by letters only:

- 2D viewports — four edge letters per viewport from
  `orientation_labels_for_plane` ([labels.rs:36](../ui/mpr_viewer/viewport_render/labels.rs#L36)),
  derived from the IOP and accounting for the coronal/sagittal `v_flip`.
- 3D pane — six LPS letters plus three axis lines, placed by projecting each axis
  onto the camera basis ([three_d_pane.rs:308](../ui/mpr_viewer/info_pane/three_d_pane.rs#L308)).

Both are correct; both are abstract. The reader has to rebuild a body from R/L/A/P/S/I,
and it is exactly that step where the failure modes of
[plan-12](plan-12-contour-seg-orientation.md) and [plan-13](plan-13-three-d-orientation.md)
— mirrored anatomy, a view flipped end for end — stay invisible. A small mannequin
badge in the corner of each viewport shows the frame instead of encoding it: handedness,
which side the viewer is standing on, and the slice plane all read at a glance.

**Verdict: feasible.** CPU-only, no new crate, no asset, no GPU work, ~430 LOC across
three independently shippable phases. The one real risk (a mirrored figure) is
structural and is addressed by construction, not by care.

## Design — one figure in patient LPS, projected per view

A mannequin of **16 convex parts** (head, nose wedge, neck, torso, and per side: upper
arm, forearm, hand, thigh, shin, foot) defined **once** in normalized DICOM LPS — `+x`
patient Left, `+y` Posterior, `+z` Superior, height 2.0 with the crown at `z = +1` and
the soles at `z = −1`. Nothing about the geometry is per-view.

Three parts carry a fixed **landmark tint** — nose `rgb(96, 156, 255)` blue, left hand
`rgb(72, 214, 126)` green, right hand `rgb(246, 96, 82)` red — the rest render in the
body colour. The tint is a second channel on top of position, not a replacement for it:
the hands stay distinguishable by where they are for a red-green colourblind reader, and
the letters remain the authority. They are also exactly the three points the handedness
tests assert on, so a reviewer can check by eye what CI checks by arithmetic.

Rendering a badge, given an orthonormal screen basis (`s` = screen-right, `u` =
screen-up, both in patient LPS):

1. `f = cross(u, s)` — the into-the-screen direction.
2. Project each part's points: `(dot(p, s), −dot(p, u))`; depth = mean `dot(p, f)`.
3. 2D convex hull per part (Andrew monotone chain, ~25 lines).
4. Sort parts by depth, far first, and paint back to front — painter's algorithm is
   exact enough for 16 disjoint convex blobs at 56 px.
5. Fit the union of hulls into the badge box (per-view fit, see *Decisions* below) and
   fill each hull with `egui::Shape::convex_polygon`.

### Why convex parts

`Shape::convex_polygon` fills correctly only for convex outlines, and a human silhouette
is not convex. Decomposing into convex parts is not a workaround — it is what makes the
depth sort possible and gives the near/far shading that keeps limbs legible against the
torso at badge size.

### The basis already exists at both call sites

| View | Basis source | Change needed |
|---|---|---|
| Axial / coronal / sagittal | `orientation_labels_for_plane`'s `(right_dir, down_dir)` | extract into `ViewBasis`, return it alongside the letters |
| 3D pane | `s`/`u` already computed in `draw_three_d_orientation_labels` | extract the same struct |
| BEV (optional, later) | `beam_direction` ([bev.rs:250](../ui/mpr_viewer/bev.rs#L250)) | new call site |

The 2D basis is verified truthful against the pixels: `PlaneBasis::for_plane`
([basis.rs:43](../ui/mpr_viewer/structure_cache/basis.rs#L43)) uses `v = normal` for
coronal/sagittal and `draw_viewport_image` then applies `v_flip` unconditionally for
those two planes ([cells.rs:41](../ui/mpr_viewer/viewport_render/cells.rs#L41)) — which
is precisely the `down = −normal` that `orientation_labels_for_plane` encodes.

**Sharing the basis is the main correctness argument**: the figure and the letters
cannot disagree, because there is one derivation. Any future orientation bug moves both
together.

## Handedness — the one real risk

A figure is read pre-attentively and trusted. A mirrored one silently contradicts a
correct letter, which is worse than drawing nothing. Mitigations:

- **Shared basis** (above) — no second derivation to get wrong.
- **Deliberate asymmetry on all three axes**: a nose wedge along `−y`, feet whose toes
  point anterior, and an L/R distinction that only resolves correctly if the projection
  is right. A symmetric mannequin would hide the bug it exists to prevent.
- **The landmark tints make the asymmetry visible**, not just present: a mirrored figure
  puts the green hand on the `R` edge, which is noticeable in a screenshot.
- **Marker-point tests.** Project a single named point and assert which screen half it
  lands in, per plane, for HFS / FFS / HFP. No clinical fixture, no GUI. The invariant
  is one line: *a point in anatomical direction D projects toward the edge labelled D*.

Prototype output for the shipped `orientation_labels_for_plane` basis (what the tests
should pin):

| IOP | Plane | Edges T/B/L/R | Camera side | Nose | Left hand |
|---|---|---|---|---|---|
| HFS | axial | A / P / R / L | Inferior | up | screen-right |
| HFS | coronal | S / I / R / L | Anterior | up, near | screen-right |
| HFS | sagittal | S / I / A / P | Left | screen-left | near |
| FFS | axial | A / P / L / R | Superior | up | screen-left |
| FFS | coronal | I / S / L / R | Anterior | down | screen-left |
| HFP | axial | P / A / L / R | Inferior | down | screen-left |

Two things worth reading off that table:

- **FFS axial is viewed from the head**, HFS axial from the feet. The letters swap R and
  L; only the figure makes the change of viewpoint obvious. This is the single best
  argument for the feature.
- **FFS coronal genuinely renders superior-at-the-bottom** (`v_flip` is unconditional
  while the FFS slice normal is `−z`). The letters already say `T=I`, so this is not a
  new bug — but the figure will render visibly upside-down and users *will* report it.
  Decide before shipping whether that is the honest display (my recommendation: yes,
  keep it, the labels already commit to it) or whether the coronal/sagittal `v_flip`
  should become IOP-aware — a separate change with its own regression risk.

## Decisions taken in the prototype

- **Per-view fit, not a fixed world scale.** An axial view foreshortens the figure to
  roughly a quarter of its coronal extent; a fixed scale would render it ~20 px tall in
  a 56 px badge. Each view fits its own projected bounding box. The badge is an
  orientation cue, never a measurement, so the varying scale costs nothing.
- **Shaded-surface fill.** Each hull is filled *opaquely* with a linear gradient from a
  fixed light at screen upper-left, the whole part dimmed by distance, plus a muted
  outline. It occludes exactly as much as a hidden-line treatment but the occluding
  shape reads as a solid body instead of a hole, and the tinted landmarks sit in it
  legibly. Three alternatives were built and compared at ship size in the artifact:
  *depth-shaded* (translucent amber, opacity tracking distance — lightest on the image
  underneath, but the far side of the body shows through the near side), *hidden-line*
  (black fill + stroke — crisp, but a body-shaped hole over the anatomy), and flat
  *silhouette* (collapses the axial view into an unreadable blob, the view that most
  needs the help). All four cost the same to compute.
- **Body colour `(226, 218, 200)`** — a warm bone that stays distinct from the amber
  letters, so the badge does not read as another annotation. The three translucent
  styles use amber `(255, 220, 0)` instead, at 16–44 % fill and 50–92 % stroke alpha.

### egui note — gradients need a `Mesh`, not `convex_polygon`

`Shape::convex_polygon` takes a single flat fill. The shaded surface therefore builds an
`epaint::Mesh` per part: a triangle fan over the hull with per-vertex colours (centroid
at the lit tone, rim vertices interpolated along the light direction). That is ~15 extra
lines and no new dependency; the other three styles stay on `convex_polygon`. If the
shaded surface is dropped, so is the `Mesh` code.

## Changes

### Phase 1 — geometry + the three 2D viewports (~360 LOC)

New `src/ui/mpr_viewer/orientation_figure.rs`:

- `const FIGURE: [&[[f32; 3]]; 16]` (or a small `LazyLock` built by `limb`/`box`/
  `ellipsoid` helpers, as in the prototype) — normalized LPS, ~200 points total.
- `pub(super) struct ViewBasis { s: [f32; 3], u: [f32; 3] }` with
  `ViewBasis::for_plane(plane, iop)` and `ViewBasis::for_camera(target, camera_pos)`.
- `fn draw(painter, rect, basis, size_px)` — project, hull, sort, fill.
- Tests: the marker-point table above; a hull test; an identity-IOP regression pin.

`labels.rs` — `orientation_labels_for_plane` re-expressed on top of
`ViewBasis::for_plane` so the letters and the figure share one derivation (letters stay
byte-identical; the existing behaviour is the pin).

`cells.rs` — new `draw_orientation_figure(painter, rect, viewer, plane)` called from
`render_viewport_cells` after the overlays and before the border. Painted only: no
`allocate`, no `Sense`, so it can never take a click from windowing or a geometry tool.
Skipped when `rect.width() < 160.0`.

Placement: bottom-right, 56 px, 6 px inset. That corner is the only free one — top-left
is the viewport name, top-right the maximize button
([labels.rs:84](../ui/mpr_viewer/viewport_render/labels.rs#L84)), the edge midpoints the
letters, and the crosshair arms already stop 22 px short of each edge
([cells.rs:114](../ui/mpr_viewer/viewport_render/cells.rs#L114)). It also clears the
axial-only eye button.

### Phase 2 — 3D pane (~30 LOC)

`three_d_pane.rs` — build a `ViewBasis` from the existing `target`/`camera_pos` (replace
the local `s`/`u` computation inside `draw_three_d_orientation_labels` with the shared
one) and draw the same badge in the pane's bottom-right corner. The figure orbits with
the camera and needs no wgpu work — it is painted over the callback like the beam
overlays already are.

### Phase 3 — setting (~40 LOC)

`AppSettings.orientation_marker: OrientationMarker { Figure, LettersOnly }`
(`#[serde(default)]`, default `Figure`) in
[settings.rs](../config/settings.rs) + [enums.rs](../config/enums.rs), a radio group in
the settings dialog next to `image_interpolation`, and the flag read in `cells.rs` /
`three_d_pane.rs`. App-wide preference, so nothing is added to `WorkspaceState`.

## Non-goals

- **No slice-position indicator on the figure.** Marking where the current slice cuts
  the body would require knowing which body region the volume covers; a head CT would
  get its slice drawn through the mannequin's abdomen. Orientation only.
- **No `PatientPosition` (0018,5100) dependency.** The figure lives in LPS, which is
  anatomy-defined; the IOP alone places it. Reading the tag would only matter for
  drawing a couch, which is out of scope.
- **No BEV badge in the first cut** — the basis is available, but the BEV already shows
  the patient outline in context, so it earns its own decision later.

## Alternatives rejected

1. **Three hand-authored silhouettes** (front/side/top, picked per plane, mirrored per
   IOP). Better looking at 40 px, but an orbiting 3D camera has no canonical pose to
   snap to, and snapping between three poses while dragging looks broken.
2. **A mannequin mesh in the wgpu scene.** Needs a licensed model or a mesh generator,
   plus a second scissored pass, and only helps the pane that is already least
   ambiguous (it has six letters and three axis lines).
3. **A labelled orientation cube.** Cheapest and unambiguous, but it restates the
   letters in a second notation rather than showing a body. Worth keeping in reserve as
   a third `OrientationMarker` value if the figure proves divisive.

## Verification

`cargo build`, `cargo clippy --all-targets`, `cargo test` (the marker-point tests are
machine-independent). Manual GUI checklist, per `.claude/skills/verify`:

1. HFS CT — figure appears bottom-right in all three 2D viewports and the 3D pane;
   in axial the soles face you, in coronal the face does, in sagittal the blue nose
   points toward the `A` edge.
2. FFS CT (or a synthetic `−x` IOP series) — axial figure now faces you, and its green
   hand sits on the edge labelled `L`. Cross-check every viewport: the figure must never
   contradict a letter.
3. Orbit the 3D pane — the figure turns with the camera and stays in sync with the six
   orbiting letters.
4. Maximize a viewport, zoom, pan, window — the badge stays put and never eats a click.
5. Shrink the window until a viewport is under ~160 px wide — the badge disappears,
   the letters remain.
6. Settings → *Letters only* → the badge disappears everywhere and the choice survives
   a restart.

---

## As built

Implemented on the `fix-tls-client` branch. Deviations from the plan above, and why:

- **The workspace persists the marker.** The plan said an app-wide preference needs
  nothing in `WorkspaceState`, but `MprState` already carries exactly this family of
  display toggles (`image_interpolation`, `contour_display`, `iso_smoothing`, …), so
  `orientation_marker` joined them (`#[serde(default)]`; older workspaces load
  unchanged and come back with the figure on). Leaving it out would have made it the
  only display setting a saved workspace forgot.
- **The fan apex is the mean of the hull vertices, not the bounding-box centre.** The
  bbox centre of a convex polygon can fall *outside* it (a thin diagonal limb does
  exactly that), which folds the triangle fan over itself. The vertex mean is always
  interior.
- **The landmark constants are the geometry.** `HAND_LEFT` / `HAND_RIGHT` / `NOSE_TIP`
  build the tinted parts directly instead of being restated next to a mirrored copy, so
  a test asserting on a landmark asserts on the pixels that get drawn. The superior /
  inferior extremes are read back out of the built figure by the tests rather than
  written down twice.
- **The handedness test split in three.** One exact assertion that the *basis* maps the
  LPS unit axes onto the edges carrying their letters; one that the figure's landmark
  pairs are dominated by the anatomical axis they stand for; one that joins them with a
  tolerance. The landmark pairs are anatomical points, not pure axes — the nose sits
  slightly above the head centre and the soles slightly to one side of the crown — so
  the out-of-plane case bounds the residual (< 0.3 × axis length) instead of asserting
  zero. Coverage is HFS / FFS / HFP / FFP / left-lateral decubitus × 3 planes.
- **The MLC pane got a badge too** (added on request, after the three planned
  phases). Its basis is `ViewBasis::for_beam(right_beam, up_beam)` — the
  *pre-collimation* beam-frame axes from `bev::compute_bev_projection`, which is what
  the beam-plane anatomy behind it is sampled with, so the figure is in register with
  that image and the collimator rotation applies to the aperture alone. Those axes are
  built exactly like `for_camera`'s (forward = beam direction), so the viewer sits at
  the source; a gantry-0 / couch-0 beam consequently reproduces the coronal viewport's
  picture, which is what the new test pins. Note the beam frame assumes HFS
  (`beam_direction`'s doc comment) — but since the figure and the anatomy share the
  frame, the badge still describes what is on screen even where that assumption does
  not hold.
- **`structure_preview.rs` was left alone.** It shares
  `draw_three_d_orientation_labels`, so it would have been a two-line addition, but it
  is a small single-ROI popup and the plan scoped phase 2 to the 3D pane.
- **Only the recommended style shipped.** The three alternatives (depth-shaded,
  hidden-line, silhouette) exist in the proposal artifact, not in the binary — the
  setting is `Figure` / `LettersOnly`, not a style picker.
