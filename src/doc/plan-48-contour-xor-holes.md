# Plan 48 — Holes in RTSTRUCT contours (XOR / even-odd)

> **Status: implemented** (2026-09-24)

> *Two closed contours of one ROI on one plane, one inside the other, describe a
> ring, not a disc; stacked over several planes they describe a pipe, not a
> cylinder. Today the application fills them as a disc/cylinder.*

---

## 1. What the standard says

PS3.3 C.8.8.6 / C.8.8.6.3 (2026d) knows two ways to encode an ROI with an
excluded interior:

| Technique | Contour Geometric Type (3006,0042) | Encoding |
|---|---|---|
| **Keyhole** | `CLOSED_PLANAR` | One polygon that runs around the outer boundary, down an arbitrarily narrow channel, around the inner boundary and back. |
| **XOR** | `CLOSEDPLANAR_XOR` | Separate polygons combined by exclusive disjunction, pairwise in any order ("the order of combination does not matter"). If any contour of an ROI is `CLOSEDPLANAR_XOR`, all contours of that ROI must be. |

`CLOSEDPLANAR_XOR` is a late addition. It was introduced so that producers
can *flag* the XOR interpretation. Most implementations never used keyholes:
they have always encoded holes as nested polygons and relied on XOR, without
flagging it. A consumer therefore has to assume that plain `CLOSED_PLANAR`
ROIs are old-style XOR ROIs too. **XOR is the rule for every closed contour,
flagged or not.**

XOR-combining all closed polygons on a plane is exactly the even-odd rule. It
is also a no-op for keyhole contours, which are one polygon each, and for
disjoint islands. So **one rule, even-odd per plane, covers old-style XOR
ROIs, flagged `CLOSEDPLANAR_XOR` ROIs, keyholes and islands**. §6 lists what it
changes for inputs that are invalid under every reading.

## 2. Current state

### 2.1 Data path

```text
rtstruct_worker::parse_structures      (3006,0042) is NOT read
  → ContourGeometry { contours, contour_sampling }   (parallel Vecs, one entry per contour)
  → structure_cache::build::resolve_contour_sampling
  → structure_mesh::build_structure_mesh
      → sdf_contour::build_sdf           ← the one place a solid is formed from contours
      → marching_tetrahedra → StructureMesh
  → every consumer (MPR outlines, DVH, volume, BEV, 3D, preview) reads the mesh
```

### 2.2 Where the hole is lost

`sdf_contour::build_2d_sdf_slice` (`src/ui/mpr_viewer/structure_mesh/sdf_contour.rs`)
computes, for each grid cell, **the minimum signed distance over the plane's
polygons**:

```rust
for poly in &polys_xy {
    let d = signed_distance_to_polygon(x_mm, y_mm, poly);   // own even-odd test
    if d < best { best = d; }
}
```

`min` of signed distance fields is a CSG **union**. Inside the inner ring, the
outer polygon returns a negative value (inside), so the inner polygon cannot
carve anything. The even-odd test inside `signed_distance_to_polygon` is per
polygon, so it handles keyholes but never sees the other polygons.

### 2.3 Consumer inventory

| Consumer | Source | Correct once the mesh is? |
|---|---|---|
| MPR slice outlines (mesh path) | `intersect_mesh_with_axis_plane` / oblique | ✅ Outlines only, so the inner surface shows up as a second ring |
| Structure volume (`voxel_mm3`) | `mesh_volume_mm3`, divergence theorem | ✅ if the cavity's triangles are oriented consistently. Needs a test (§5). |
| DVH | `point_in_mesh`, oblique-ray parity | ✅ Parity handles nested surfaces |
| 3D pane / structure preview | mesh | ✅ Check lighting and culling on inner walls manually |
| BEV cut / shadow | mesh | ✅ A pipe seen along its axis casts a ring shadow. Check manually. |
| Raw-contour fallback, **in-plane** (`raw_axial_segments`, vertices) | contours | ✅ Draws each polygon as a polyline, so both rings are drawn |
| Raw-contour fallback, **perpendicular** (`raw_perpendicular_segments`) | contours | ❌ Pairs entry/exit crossings **per contour**, so a coronal cut through a donut draws a full rib `[-R, R]` over the inner rib `[-r, r]` instead of `[-R,-r] ∪ [r,R]` |
| ROI table centre / cursor jump | mean of contour points | ✅ Acceptable (a ring's centroid is its centre) |
| Build-cost estimate | bounding box | ✅ unaffected |
| RT-bundle outline preview | polylines | ✅ unaffected |
| `ContourGeometricType` | not parsed | ⚠ `OPEN_PLANAR` / `OPEN_NONPLANAR` contours are treated as closed polygons today. Under even-odd, a stray open contour would also carve. |

**Conclusion:** the fix is small and central. The SDF slice builder has to
combine the polygons of a plane with even-odd parity instead of `min`, and the
perpendicular raw fallback has to pair crossings per plane instead of per
contour. Everything else follows from the mesh.

## 3. Design

### 3.1 Even-odd SDF per plane (core)

Split `signed_distance_to_polygon` into its two existing halves:

- `crossing_parity(px, py, poly) -> bool`: the existing even-odd ray test,
  unchanged (keep the signed-denominator comment and fix from `66a1ae6`).
- `min_dist2_to_polygon(px, py, poly) -> f32`: the existing segment-distance
  loop.

`build_2d_sdf_slice` then does, per cell:

```rust
let mut inside = false;
let mut best_d2 = f32::INFINITY;
for poly in &polys_xy {
    inside ^= crossing_parity(x, y, poly);          // XOR across the plane
    best_d2 = best_d2.min(min_dist2_to_polygon(x, y, poly));
}
*cell = if inside { -best_d2.sqrt() } else { best_d2.sqrt() };
```

This is a correct SDF of the XOR region. Its boundary is a subset of the union
of all polygon edges, and the nearest edge of *any* polygon is the nearest
boundary, except where two edges coincide, which is harmless. The cost is the
same as today (one pass over every edge per cell). Keep
`signed_distance_to_polygon` as a thin wrapper over the two halves so its tests
stay.

The tilted (HDSS) path feeds `build_2d_sdf_slice` the same way, using
stack-frame coordinates, so it needs no extra work.

**Between planes, nothing changes.** `fill_slice_from_stack` linearly
interpolates the two bracketing 2-D SDFs:

- **Pipe** (ring on every plane): interpolating ring into ring gives a ring.
- **Enclosed cavity** (hole only on the middle planes): the hole tapers shut
  between the last holed plane and the first solid plane. That matches how the
  outer surface already closes between planes.
- **Hole open at the end planes**: the end cap is `(s + dz).clamp(0, cap)`
  over the ring SDF, so the pipe stays open at its ends. That is correct.

### 3.2 Pre-conditioning the plane group

In `build_sdf`, step 3 (plane grouping), before building each slice:

1. **Drop exact duplicates.** Two polygons on one plane with the same vertex
   count and every vertex within ~0.01 mm (allowing a cyclic shift of the start
   point) cancel each other under XOR, so the slice would lose that part of the
   ROI. Some exporters write duplicates. Keep one and log `warn!` with the ROI
   name. `build_sdf` does not know the name, so log from `build.rs`, or return
   a count.
2. **Leave everything else alone.** Crossing (non-nested, overlapping) polygons
   are invalid under both techniques. XOR is the standard-conforming reading,
   so apply it and log `debug!` once per ROI. Detecting crossings costs
   O(edges²) per plane; do it only behind `log_enabled!(Debug)`, or skip it.

### 3.3 Contour Geometric Type (3006,0042)

- `model::structures`: add
  `enum ContourGeometricType { ClosedPlanar, ClosedPlanarXor, OpenPlanar, OpenNonplanar, Point }`
  and a `geometric_type` field on **`ContourSamplingMetadata`**. That struct
  already sits in a Vec parallel to `contours`, so no new side array is created
  and contour index `k` stays the single key. Default to `ClosedPlanar` when
  the tag is missing or unknown (lenient parsing, `debug!` on unknown values).
- `rtstruct_worker`: add `const TAG_CONTOUR_GEOMETRIC_TYPE: Tag = Tag(0x3006, 0x0042);`,
  read it in the contour-item loop into `ParsedContour`, and carry it through
  both `ContourSamplingMetadata { … }` construction sites (the standalone path
  near line 859 and the MPR path near line 1399).
- `resolve_contour_sampling`: skip every type that is not closed
  (`Point`, `OpenPlanar`, `OpenNonplanar`) so they never enter the SDF.
  `ResolvedContourSampling.contour_index` keeps pointing at the original
  index. Open contours still draw through the raw polyline path.
  - Optional polish: have the raw in-plane draw leave out the closing edge for
    open contours.
- The flag does **not** switch the combination rule: `ClosedPlanar` and
  `ClosedPlanarXor` both take the even-odd path (§1). If an ROI mixes
  `CLOSEDPLANAR_XOR` with other types, which the standard forbids, log `warn!`
  and apply even-odd to all its closed contours anyway.
- The ROI table tooltip could show "contains holes" when a plane contains
  nested contours. This is optional and not needed for correctness.

### 3.4 Perpendicular raw fallback

`raw_perpendicular_segments` builds ribs per contour, then groups the contours
into planes by height. Reorder the steps:

1. Group the contours into planes first. Reuse the existing height clustering;
   `median_plane_gap` currently runs on rib entries, so switch it to per-contour
   mean heights.
2. For each plane group, collect the `contour_crossings_at` points of **all**
   its contours, sort them by `u`, and pair them consecutively. With each
   polygon's crossing count even (the half-open convention already guarantees
   this), the merged list is even, and consecutive pairing is exactly even-odd
   across the plane. Disjoint islands give the same ribs as today. A donut gives
   two ribs.
3. The ladder logic runs on the grouped ribs and needs no change.

## 4. Phases

1. **SDF even-odd** (§3.1 + duplicate removal from §3.2) with unit tests. This
   fixes the mesh and therefore all views, DVH and volume.
2. **Raw perpendicular fallback** (§3.4) with unit tests. This fixes what is
   shown before the mesh is built and for structures deferred as large.
3. **Contour Geometric Type** (§3.3). It is independent, but it protects
   phase 1 from open contours carving holes.
4. Update the user documentation in `doc/` if it describes structure display.
   Note there that nested contours are shown as holes.

## 5. Tests (machine-independent, synthetic contours)

Put these in `structure_mesh/mod.rs` next to the existing contour-mesh volume
tests, and in `sdf_contour.rs` / `raw_contour.rs`:

- **Donut slice:** a 2-D SDF over circle R=20 plus circle r=10 is positive at
  the centre, negative at radius 15, and positive outside.
- **Pipe volume:** 10 planes of (R=20, r=10) → `voxel_mm3 ≈ π(R²−r²)·h`,
  within the tolerance the existing cylinder test uses. The same stack with
  only the outer ring still gives `πR²h`, as a regression check.
- **Enclosed cavity:** outer ring on planes 0..10 and inner ring on planes
  3..7. `point_in_mesh` is false at the cavity centre and true in the wall.
  The volume is below the solid cylinder's. This asserts that the cavity's
  triangles are oriented consistently, which is what `mesh_volume_mm3`'s signed
  sum relies on.
- **Island in hole:** three nested rings (R=20, 12, 5) give solid, hole, solid,
  checked with `point_in_mesh` at radius 0, 8 and 16.
- **Disjoint islands:** unchanged volume (regression).
- **Duplicate contour:** the same circle twice on one plane keeps the full disc,
  not an empty one.
- **Tilted (HDSS) pipe:** the donut stack rotated 30° keeps the hole. Reuse the
  tilted fixtures.
- **Keyhole contour:** a single polygon with a narrow channel has its volume
  roughly equal to the ring's, and its result is unchanged by this plan.
- **Raw perpendicular:** a coronal cut through a donut stack gives two ribs per
  plane, `[-R,-r]` and `[r,R]`. The existing `coronal_two_islands_same_plane_not_laddered`
  test still passes.
- **Geometric Type parsing:** an `OPEN_PLANAR` contour inside a closed one does
  not change the mesh volume. A missing tag counts as `CLOSED_PLANAR`.

## 6. Risks and trade-offs

- **Behaviour change for invalid data.** Duplicates are handled in §3.2.
  Overlapping same-ROI polygons that an exporter meant as a union will now lose
  their overlap. XOR is the only interpretation consumers can assume, so that
  input is ambiguous at best, and the log names the ROI. If this
  shows up in real data, a per-ROI fallback ("union if no polygon is fully
  contained in another") can be added later. It is not built now, to keep the
  rule simple and predictable.
- **Thin walls on coarse grids.** Large ROIs get a coarsened SDF grid and a
  box blur (`build_sdf_with_budget`). A wall thinner than about two grid cells
  can close up or break apart. This is an existing limitation that holes make
  more visible; log it only.
- **SDF near keyhole seams.** A zero-width channel puts distance 0 along the
  seam. This is unchanged from today, and even-odd parity does not affect it.
- **Invariants.** The structure index `i` is untouched. Contour index `k` stays
  aligned because the new data lives in the existing parallel
  `contour_sampling` entry. No coordinate-frame changes: everything happens in
  the SDF grid frame, which is already in MPR-local mm or the stack frame.

## 6a. Implementation notes

- **Plane grouping tolerance.** `build_sdf` grouped contours into planes
  within `0.25·dz` of the *CT* spacing. Under union that silently merged
  neighbouring planes of a contour stack denser than the images (HDSS under
  thick CT, or the DVH tests' 0.49 mm sphere under a 2 mm grid); under XOR the
  merged neighbours cancel. The tolerance is now
  `0.25·min(dz, median contour plane gap)` (`contour_plane_gap`).
  Test: `dense_contour_planes_are_not_merged`.
- **Duplicates** are dropped in `resolve_contour_sampling` (which now takes the
  ROI name for the `warn!`), not in `build_sdf`. Reversed winding counts as a
  duplicate as well as a cyclic shift.
- The crossing-polygon `debug!` from §3.2 was skipped.
- Open contours draw without their closing edge in the raw axial view
  (§3.3 polish), and are left out of the raw perpendicular rib pairing.

## 7. Manual GUI checklist (user)

You need an RTSTRUCT with a ring-shaped ROI, such as a PTV ring, "Ring"
avoidance structures or a hollow organ. Use the `find-test-data` skill, or a
synthetic RTSTRUCT (pipe with a closed cavity).

1. Axial view: the ring ROI shows two outlines and nothing in the centre (this
   worked before too).
2. **Coronal and sagittal views through the centre:** two separate walls, not
   one filled band. Check both before the mesh finishes (raw fallback) and
   after.
3. 3D pane and structure preview: a hollow pipe, with the inner wall visible
   from the open ends and lit correctly.
4. ROI table volume ≈ outer minus inner. Compare with the TPS-reported volume.
5. DVH of the ring vs. its filled counterpart: the ring's DVH excludes the
   interior dose.
6. BEV along the pipe axis: a ring-shaped shadow.
7. Regression: ordinary ROIs (BODY, organs with several islands per slice, a
   tilted HDSS set) look the same as before.
