# Plan 18 — Depth-shaded ghost contours (out-of-plane tilt cue)

## Context

In raw contour mode (`ContourDisplay::Raw`) a tilted HDSS contour is clipped
against the axial capture slab: the part inside the slab is drawn solid and
thick, the remainder of the same polygon is drawn as faint "ghost" context.
See [raw_contour.rs](../ui/mpr_viewer/structure_cache/raw_contour.rs):
`append_slab_clipped_polygon` splits every edge at the slab boundary into a
`solid` sub-segment and up to two `ghost` remainders, and
[overlay_draw.rs:195-206](../ui/mpr_viewer/structure_cache/overlay_draw.rs#L195-L206)
paints them:

```rust
let ghost_stroke = Stroke::new(1.0, color.gamma_multiply(0.35));
```

So today *every* ghost pixel looks the same, no matter whether that piece of
the contour is 0.3 mm or 30 mm off the displayed plane, and no matter on
**which side** of the plane it lies. The viewer sees "this contour continues
somewhere else" but gets no sense of direction — the single most useful piece
of information for a tilted stack.

Ghost segments are produced by the axial path only; coronal / sagittal return
`ghost: Vec::new()` (they draw ribs + dashed ladders instead).

## Goal

Turn the flat ghost into a **depth cue**: the further a ghost piece lies
*behind* the displayed plane (into the screen), the darker it is drawn; the
further it lies *in front* of the plane (toward the viewer), the lighter it is
drawn. Both directions additionally lose a little opacity and line width with
distance, so the existing "fading out" reading is preserved and only gains a
sign.

Non-goals: the solid in-slab segments, the vertex dots, the dashed ladders and
the smoothed (mesh) display mode all keep their current appearance.

## Design decisions

### 1. Depth is the signed slab offset already computed during clipping

`edge_slab_interval` already evaluates `w = dot(p, basis.fixed) − plane_mm` for
both endpoints of every edge, and the clip parameters `t0`/`t1` give the same
quantity at the cut points by linear interpolation (`w(t) = wa + t·dw`). No new
geometry pass is needed: the ghost pieces just have to **carry** their two
endpoint offsets instead of throwing them away.

### 2. "Into the screen" is derived from the basis, not hard-coded

Depth must be signed relative to the *viewer*, and `basis.fixed` points along
whichever direction the IOP happens to give (e.g. +z for HFS, −z for FFS), so a
hard-coded "superior is away" would invert on half the patient positions.

Each viewport draws `basis.u` to the right and `basis.v` downward (or upward
when `v_flip` is set — coronal / sagittal, see
[cells.rs:39](../ui/mpr_viewer/viewport_render/cells.rs#L39)). With screen-right
`r` and screen-down `d` in a right-handed patient (LPS) frame, the direction
**into the screen** is `r × d`. Hence

```rust
let down = if v_flip { neg3(basis.v) } else { basis.v };
let sign = dot3(cross3(basis.u, down), basis.fixed).signum(); // ±1
```

and the viewer-relative depth of a point is `sign · w`, positive = away from
the viewer. This is exactly the convention the orientation labels already use
([labels.rs:41-51](../ui/mpr_viewer/viewport_render/labels.rs#L41-L51)) and it
stays correct for every axis-aligned patient position because it follows what
the viewport *draws* rather than an anatomical direction. For identity/HFS it
evaluates to axial +1, coronal +1, sagittal −1: the HFS axial view is read from
the feet, so superior is *behind* the plane. An FFS axial is drawn with the
patient's right on screen-right — i.e. read from the head — so there *inferior*
is behind the plane, and the formula produces that automatically.

### 3. Shading = hue-preserving luminance shift, not just alpha

Behind the plane, the ROI colour is blended toward a near-background gray; in
front of it, toward near-white. Blending toward a *gray* rather than pure black
keeps very dark ROI colours (navy, dark green) from collapsing to invisible and
keeps the ROI identifiable by hue in both directions. `Color32::lerp_to_gamma`
(ecolor 0.35) does the blend in gamma space, which is what "looks half as
bright" means perceptually.

Alpha and width still decay with |depth|, but **asymmetrically**: the image
background is near-black, so alpha decay *is* darkening once composited.
Behind the plane that reinforces the cue (0.45 → 0.18); in front of it a
symmetric decay would drag the composited colour back toward black and cancel
the lightening, so the front side stays near-opaque (0.45 → 0.38) and conveys
distance through width and the blend toward white instead. The unit test
measures premultiplied luminance — what the stroke looks like over black —
precisely to pin this down.

Proposed constants (all in one place, easy to retune after seeing it):

| constant | value | meaning |
| --- | --- | --- |
| `BEHIND_TARGET` | `Color32::from_gray(8)` | blend target for pieces away from the viewer |
| `FRONT_TARGET` | `Color32::WHITE` | blend target for pieces toward the viewer |
| `MAX_BEHIND_BLEND` | `0.85` | blend fraction reached at large depth |
| `MAX_FRONT_BLEND` | `0.8` | idem, lighter side |
| `ALPHA_NEAR` | `0.55` | `gamma_multiply` factor at the slab edge (today: flat `0.35`) |
| `ALPHA_BEHIND_FAR` | `0.22` | opacity far behind the plane |
| `ALPHA_FRONT_FAR` | `0.5` | opacity far in front (see below) |
| `WIDTH_NEAR` / `WIDTH_FAR` | `1.2` / `0.7` px | stroke width at the slab edge / far away (today: flat `1.0`) |

Both blends push nearly all the way to their target. A first cut at 0.65 / 0.55
was measured on real data as "no colour difference visible": at 1 px and partial
opacity, over a textured CT image, a half-way blend simply does not read.

### 4. Saturating (exponential) depth curve, normalised per ROI

`t = 1 − exp(−|depth| / k)`. At one `k` out of plane the shading is 63 % of the
way to its extreme, at 3·k it is 95 %.

Why exponential rather than "linear over a fade range": there is no natural
maximum ghost depth (a strongly tilted ring can extend tens of mm), so any
linear range picks an arbitrary point where the gradient stops changing, and
the ghost of a steep contour would be one flat slab of colour again. The
exponential keeps *some* gradient everywhere while still concentrating it in
the near-plane region, which is where the eye actually reads the tilt.

**`k` is normalised to the ROI's own ghost extent on the current slice:**

```rust
let k = (ghost_extent_mm / 2.5).max(axial_tol.max(0.05)); // mm
```

so the farthest ghost piece always lands at `t ≈ 0.92` and the full dark→light
ramp is spent on the geometry that is actually on screen. The first
implementation used a fixed scale (one image slice thickness) and was
**invisible on real data** — a gently tilted ROI never leaves the flat part of
the curve, so every ghost piece came out near-identical. The floor at the
capture slab stops a ghost that barely pokes out of the slab from getting
full contrast over a fraction of a millimetre.

The cost is that brightness rescales slightly as the extent changes while
scrolling; for a tilted stack the extent varies smoothly (same tilt, similar
ring diameter), so it reads as a gradient shifting rather than a flicker.

Far pieces are **not culled** — that would change what is on screen today. They
just converge to the floor alpha/width and stay as faint context.

### 5. Per-piece subdivision, driven by the piece's own depth span

`painter.line_segment` is single-coloured, so a gradient needs several draws
per edge. Splitting *every* ghost edge would multiply the painter load on dense
HDSS contours (thousands of points, each spanning a fraction of a millimetre in
depth), so subdivision is decided per piece from its actual depth span:

```rust
let n = ((wb - wa).abs() / (0.35 * k)).ceil().clamp(1.0, 8.0) as usize;
```

Dense contours get `n = 1` (colour taken at the piece's midpoint depth) and
cost exactly what they cost today; coarse polygons whose single edge crosses
several millimetres of depth get a smooth ramp. Sub-segments are interpolated
in screen space (both endpoints are already projected) and depth is lerped in
parallel, so no extra projection work.

### 6. Where the code lives

The colour/width mapping is pure arithmetic and deserves its own testable
module rather than more inline constants in the painting loop:
`structure_cache/depth_shade.rs`, holding `view_depth_sign`, the shading
function and the subdivision count. `overlay_draw.rs` keeps only the loop.

## Implementation steps

**1. `raw_contour.rs` — carry depth on ghost pieces.**

```rust
/// One out-of-slab ghost piece: the projected endpoints plus each endpoint's
/// signed offset from the displayed plane along `basis.fixed` (mm). The sign
/// is in patient space; the viewport turns it into a viewer-relative depth.
pub(super) struct GhostSegment {
    pub(super) a: [f32; 2],
    pub(super) b: [f32; 2],
    pub(super) wa: f32,
    pub(super) wb: f32,
}
```

- `RawContourSegments.ghost: Vec<GhostSegment>` (solid/dashed unchanged).
- `edge_slab_interval` additionally returns (or recomputes for the caller) the
  edge's `wa`/`dw`; simplest is to have it return `Option<(f32, f32)>` as today
  plus a tiny helper `edge_offsets(a, b, plane_mm, basis) -> (f32, f32)` used by
  `append_slab_clipped_polygon` — keeps the clip maths untouched.
- In `append_slab_clipped_polygon`, the three ghost cases become:
  - head remainder `(pa → s0)`: `wa = w(0)`, `wb = w(t0)`
  - tail remainder `(s1 → pb)`: `wa = w(t1)`, `wb = w(1)`
  - fully-outside edge: `wa = w(0)`, `wb = w(1)`
  with `w(t) = wa + t·dw`.
- Update the doc comment on `RawContourSegments` to say ghost pieces are
  depth-tagged.

**2. New `structure_cache/depth_shade.rs`.**

```rust
/// +1 when increasing `dot(p, basis.fixed)` goes away from the viewer.
pub(super) fn view_depth_sign(basis: &PlaneBasis, v_flip: bool) -> f32;

/// Stroke for a ghost piece at viewer-relative `depth_mm`
/// (positive = behind the plane) with depth scale `k_mm`.
pub(super) fn ghost_stroke(base: Color32, depth_mm: f32, k_mm: f32) -> Stroke;

/// How many sub-segments a ghost piece spanning `wa..wb` needs.
pub(super) fn ghost_subdivisions(wa: f32, wb: f32, k_mm: f32) -> usize;

/// Depth scale: ~one slice thickness, never below the capture slab.
pub(super) fn depth_scale_mm(dz: f32, axial_tol_mm: f32) -> f32;
```

`ghost_stroke` computes `t = 1 − exp(−|depth|/k)`, picks target colour and max
blend by `depth.is_sign_positive()`, `base.lerp_to_gamma(target, blend·t)`, then
`gamma_multiply(lerp(ALPHA_NEAR, ALPHA_FAR, t))` and width
`lerp(WIDTH_NEAR, WIDTH_FAR, t)`.

**3. `overlay_draw.rs` — thread depth through and paint the ramp.**

- The ghost member of `StructureDraw` becomes `Vec<(Pos2, Pos2, f32, f32)>`
  (screen endpoints + endpoint depths). The tuple now has five heterogeneous
  members and is destructured in three places, so convert `StructureDraw` into a
  named struct (`si`, `color`, `solid`, `ghost`, `dashed`) in the same change —
  the hit-test loop then reads `d.solid` instead of `(_, _, segs, _ghost, _dashed)`.
- Keep the axial tolerance that was computed for `raw_contour_segments` and
  derive `k = depth_scale_mm(dz, axial_tol)` per structure (the tolerance is
  per-ROI, so `k` is too).
- Compute `sign = view_depth_sign(&basis, v_flip)` once per viewport.
- Painting replaces the single `ghost_stroke` with:

```rust
for (a, b, wa, wb) in ghost {
    let n = ghost_subdivisions(*wa, *wb, k);
    for i in 0..n {
        let (t0, t1) = (i as f32 / n as f32, (i + 1) as f32 / n as f32);
        let mid = sign * lerp(*wa..=*wb, 0.5 * (t0 + t1));
        painter.line_segment(
            [lerp_pos(*a, *b, t0), lerp_pos(*a, *b, t1)],
            ghost_stroke(*color, mid, k),
        );
    }
}
```

Ghost stays painted **before** solid/dashed so the in-plane contour always wins
the overlap, and it is still excluded from hit-testing.

**4. Fix up the existing tests** in `raw_contour.rs` that pattern-match ghost
tuples (`tilted_axial_contour_clips_to_slab_with_ghost` inspects
`(a, b)` pairs; `segs.ghost.is_empty()` assertions are unaffected).

## Tests (`cargo test`)

New, in `depth_shade.rs`:

1. `view_depth_sign_matches_display_convention` — identity IOP gives axial +1,
   coronal +1 (`v_flip`), sagittal −1; an FFS axial (whose `fixed` is −z) also
   gives +1, because that image is drawn read-from-the-head.
2. `behind_darkens_front_lightens` — for a mid-gray ROI colour, luminance at
   `+k` is below the base and at `−k` above it, and `+3k` is darker than `+k`
   (monotonic in both directions).
3. `shading_is_continuous_at_zero` — `ghost_stroke(c, +ε)` ≈ `ghost_stroke(c, −ε)`
   ≈ the near-plane appearance (no visible seam where a ghost crosses the slab).
4. `alpha_and_width_decay_and_floor` — width/alpha are monotonically decreasing
   in |depth| and never below the `*_FAR` floors.
5. `subdivisions_scale_with_depth_span` — sub-millimetre spans give 1, a span of
   several `k` gives >1 and is clamped at 8.
6. `dark_roi_colour_stays_visible` — a very dark base colour blended toward
   `BEHIND_TARGET` still differs from the background gray (guards the "navy ROI
   disappears" regression).

New, in `raw_contour.rs`:

7. `ghost_pieces_carry_signed_offsets` — using the existing `tilted_rect`
   fixture: every ghost piece's `wa`/`wb` equal `dot(endpoint, fixed) − plane_mm`
   within tolerance, pieces below the slab are negative, above positive, and the
   clipped end of a head/tail remainder is exactly ±`tol`.
8. `planar_in_slab_contour_has_no_ghost` — already covered by
   `identity_axial_raw_segments_unchanged`; extend it to assert the new field is
   empty (no behavioural drift for BRTO-style 1:1 data).

## Manual GUI checklist (user-verified)

Dataset: an HDSS RTSTRUCT with tilted contours (see the `find-test-data` skill;
the same case used for the raw-mode/ladder work). Settings → contours:
display **Raw**, capture **Auto**.

1. Axial viewport, tilted ROI: the in-slab part is unchanged (thick, full
   colour). The ghost now visibly ramps — one side of the ring trending dark,
   the opposite side trending light.
2. Scroll one slice: the dark and light halves swap ends smoothly; nothing
   pops or flickers.
3. The bright (toward-viewer) half is the part that lies on the slices you
   reach by scrolling *toward* the viewer — check against the slice index
   changing in the expected direction, and against a coronal/sagittal rib
   confirming which end of the ring is superior.
4. A flat (non-tilted) ROI on the same study still shows no ghost at all.
5. Smoothed (mesh) mode: unchanged, no ghost.
6. Dark-coloured ROI (e.g. dark blue): the behind-half is still discernible
   against the black background.
7. Hover: ghost pieces still do not hover/highlight the ROI, and the vertex
   dots and tooltip behave as before.
8. Performance: scrolling through a dense HDSS ROI stays smooth (the `n = 1`
   fast path should make this a no-op).

Then `cargo build`, `cargo clippy --all-targets`, `cargo test`.

## Settled

1. **Direction convention: confirmed.** *Behind* the plane (away from the
   viewer, `u × down`) darkens, *in front* lightens. For a standard HFS axial
   view that means superior = darker.
2. **Always on.** No settings toggle, no `settings.toml` field — the effect only
   touches raw-mode ghost pixels, which exist solely for this purpose.
3. **Depth scale: normalised to the ROI's ghost extent** (revised after the
   first build). `dz` was tried and rejected — see design decision 4: a fixed
   scale leaves gently tilted ROIs in the flat part of the curve, which on real
   data looked like no shading at all. `depth_scale_mm` remains the single knob
   (via `RAMP_SPAN`) if the ramp needs to be gentler or harsher.
